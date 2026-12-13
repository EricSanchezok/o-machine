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
  draftProject: BotProjectRef | null;
  draftModel: string | null;
  draftReasoningEffort: OracleReasoningEffort | null;
  sidebarView: BotSidebarView;
  searchQuery: string;
  configSheetOpen: boolean;
  projectDialogOpen: boolean;
  editingProject: WorkspaceProject | null;
  capabilityGroups: BotCapabilityGroupItem[];
  capabilityGroupsLoaded: boolean;

  selectBot: (botId: string) => void;
  startDraft: (project?: BotProjectRef | null) => void;
  setDraftProject: (project: BotProjectRef | null) => void;
  setDraftModel: (model: string | null) => void;
  setDraftReasoningEffort: (effort: OracleReasoningEffort | null) => void;
  openArchivedView: (keepQuery?: boolean) => void;
  closeArchivedView: () => void;
  setSearchQuery: (query: string) => void;
  setConfigSheetOpen: (open: boolean) => void;
  openProjectDialog: (editing?: WorkspaceProject | null) => void;
  closeProjectDialog: () => void;
  setCapabilityGroups: (groups: BotCapabilityGroupItem[]) => void;
  resetForMachineSwitch: () => void;
}

export const useBotWorkspaceStore = create<BotWorkspaceStoreState>((set) => ({
  mode: 'bot',
  selectedBotId: null,
  draftProject: null,
  draftModel: null,
  draftReasoningEffort: null,
  sidebarView: 'active',
  searchQuery: '',
  configSheetOpen: false,
  projectDialogOpen: false,
  editingProject: null,
  capabilityGroups: [],
  capabilityGroupsLoaded: false,

  selectBot: (botId) =>
    set({
      mode: 'bot',
      selectedBotId: botId,
      configSheetOpen: false,
    }),

  startDraft: (project = null) =>
    set({
      mode: 'draft',
      selectedBotId: null,
      draftProject: project,
      configSheetOpen: false,
    }),

  setDraftProject: (draftProject) => set({ draftProject }),
  setDraftModel: (draftModel) => set({ draftModel }),
  setDraftReasoningEffort: (draftReasoningEffort) => set({ draftReasoningEffort }),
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

  openProjectDialog: (editing = null) =>
    set({
      projectDialogOpen: true,
      editingProject: editing,
    }),

  closeProjectDialog: () =>
    set({
      projectDialogOpen: false,
      editingProject: null,
    }),

  setCapabilityGroups: (capabilityGroups) =>
    set({ capabilityGroups, capabilityGroupsLoaded: true }),

  resetForMachineSwitch: () =>
    set({
      mode: 'bot',
      selectedBotId: null,
      draftProject: null,
      draftModel: null,
      draftReasoningEffort: null,
      sidebarView: 'active',
      searchQuery: '',
      configSheetOpen: false,
      projectDialogOpen: false,
      editingProject: null,
      capabilityGroups: [],
      capabilityGroupsLoaded: false,
    }),
}));
