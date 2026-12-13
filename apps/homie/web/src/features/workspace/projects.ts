import { useCallback, useEffect, useMemo } from 'react';
import { create } from 'zustand';
import { homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { fileBasename } from '@/design/format';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';

export interface WorkspaceNodeInfo {
  namespace: string;
  isLocal: boolean;
  label: string;
}

export interface WorkspaceProject {
  node: string;
  isLocal: boolean;
  nodeLabel: string;
  workspaceId: string;
  name: string;
  root: string;
  extraDirs: string[];
  isDefault: boolean;
  healthy: boolean;
  healthReason: string | null;
  runningProcs: number;
}

export interface UpsertWorkspaceProjectInput {
  node: string;
  workspaceId: string;
  name?: string;
  root?: string;
  extraDirs: string[];
  createIfMissing?: boolean;
}

interface RawWorkspaceStatus {
  workspace_id?: string;
  id?: string;
  name?: string | null;
  root?: string;
  extra_dirs?: string[];
  is_default?: boolean;
  running_procs?: number;
  health?: { status?: string; reason?: string };
}

const MAX_WORKSPACE_ID_LEN = 64;

/**
 * Deterministically derives a valid `workspace@1.0` identifier (`1..=64` lowercase ASCII
 * `[a-z0-9._-]`, alphanumeric boundaries, no `..`) from a human name or directory path,
 * gracefully handling pure-Chinese names and avoiding collisions against `existingIds`.
 */
export function deriveWorkspaceId(
  name: string,
  rootPath: string,
  existingIds: ReadonlySet<string>,
): string {
  const slugify = (raw: string): string => {
    const cleaned = raw
      .toLowerCase()
      .replace(/[^a-z0-9._-]+/g, '-')
      .replace(/\.{2,}/g, '.')
      .replace(/-{2,}/g, '-')
      .replace(/^[^a-z0-9]+|[^a-z0-9]+$/g, '');
    return cleaned.slice(0, MAX_WORKSPACE_ID_LEN).replace(/[^a-z0-9]+$/g, '');
  };

  let base = slugify(name);
  if (!base && rootPath.trim()) {
    base = slugify(fileBasename(rootPath.trim()));
  }
  if (!base || base === 'default') {
    base = `proj-${Date.now().toString(36).slice(-5)}`;
  }

  if (!existingIds.has(base)) {
    return base;
  }
  for (let suffix = 2; suffix < 1000; suffix += 1) {
    const tag = `-${suffix}`;
    const candidate = `${base.slice(0, MAX_WORKSPACE_ID_LEN - tag.length).replace(/[^a-z0-9]+$/g, '')}${tag}`;
    if (!existingIds.has(candidate)) {
      return candidate;
    }
  }
  return `${base.slice(0, 48)}-${Date.now().toString(36)}`;
}

export function workspaceProjectKey(node: string, workspaceId: string): string {
  return `${node}::${workspaceId}`;
}

export async function upsertWorkspaceProject(input: UpsertWorkspaceProjectInput): Promise<void> {
  const payload: Record<string, unknown> = {
    workspace_id: input.workspaceId,
    extra_dirs: input.extraDirs,
    create_if_missing: Boolean(input.createIfMissing),
  };
  const trimmedName = input.name?.trim();
  if (trimmedName) {
    payload.name = trimmedName;
  }
  const trimmedRoot = input.root?.trim();
  if (trimmedRoot) {
    payload.root = trimmedRoot;
  }
  await callExtensionJson(input.node, 'workspace.upsert', payload);
}

export async function removeWorkspaceProject(
  node: string,
  workspaceId: string,
  force = true,
): Promise<void> {
  await callExtensionJson(node, 'workspace.remove', {
    workspace_id: workspaceId,
    force,
  });
}

export interface LocalProjectPickResult {
  node: string;
  workspaceId: string;
  name: string;
  created: boolean;
}

function normalizePathForMatch(raw: string): string {
  const trimmed = raw.trim().replace(/[\\/]+$/, '');
  return trimmed.length > 0 ? trimmed : raw.trim();
}

/**
 * One-step native OS folder picker flow for local `workspace@1.0` nodes:
 * opens the OS directory chooser immediately, deduplicates against already-mounted local roots,
 * and upserts the logical project using the folder basename with zero intermediate form steps.
 */
export async function pickAndCreateLocalProject(
  localNode: WorkspaceNodeInfo,
  existingProjects: readonly WorkspaceProject[],
  defaultPath?: string,
): Promise<LocalProjectPickResult | null> {
  const picked = await homieBridge.pickDirectory({
    title: '选择项目文件夹',
    defaultPath: defaultPath?.trim() || undefined,
  });
  if (!picked) return null;

  const normalizedPicked = normalizePathForMatch(picked);
  const existing = existingProjects.find(
    (p) => p.node === localNode.namespace && normalizePathForMatch(p.root) === normalizedPicked,
  );
  if (existing) {
    return {
      node: existing.node,
      workspaceId: existing.workspaceId,
      name: existing.name,
      created: false,
    };
  }

  const existingIds = new Set(
    existingProjects.filter((p) => p.node === localNode.namespace).map((p) => p.workspaceId),
  );
  const folderName = fileBasename(normalizedPicked) || 'project';
  const workspaceId = deriveWorkspaceId(folderName, normalizedPicked, existingIds);

  await upsertWorkspaceProject({
    node: localNode.namespace,
    workspaceId,
    name: folderName,
    root: normalizedPicked,
    extraDirs: [],
    createIfMissing: false,
  });

  return {
    node: localNode.namespace,
    workspaceId,
    name: folderName,
    created: true,
  };
}

interface WorkspaceProjectsCacheState {
  projects: WorkspaceProject[];
  loading: boolean;
  lastScopeKey: string;
  reqSeq: number;
  setLoading: (loading: boolean) => void;
  fetchForNodes: (scopeKey: string, nodes: readonly WorkspaceNodeInfo[]) => Promise<void>;
}

const useWorkspaceProjectsStore = create<WorkspaceProjectsCacheState>((set, get) => ({
  projects: [],
  loading: false,
  lastScopeKey: '',
  reqSeq: 0,
  setLoading: (loading) => set({ loading }),
  fetchForNodes: async (scopeKey, nodes) => {
    const reqId = get().reqSeq + 1;
    set({ reqSeq: reqId, lastScopeKey: scopeKey });
    if (nodes.length === 0) {
      set({ projects: [], loading: false });
      return;
    }
    set({ loading: true });
    try {
      const batches = await Promise.all(
        nodes.map(async (node) => {
          try {
            const parsed = await callExtensionJson<{ workspaces?: RawWorkspaceStatus[] }>(
              node.namespace,
              'workspace.list',
            );
            return (parsed.workspaces ?? []).map<WorkspaceProject>((item) => {
              const workspaceId = item.workspace_id ?? item.id ?? 'default';
              const displayName =
                item.name?.trim() ||
                (workspaceId === 'default' && item.root ? fileBasename(item.root) : workspaceId);
              const healthStatus = item.health?.status ?? 'ready';
              return {
                node: node.namespace,
                isLocal: node.isLocal,
                nodeLabel: node.label,
                workspaceId,
                name: displayName,
                root: item.root ?? '',
                extraDirs: item.extra_dirs ?? [],
                isDefault: item.is_default ?? workspaceId === 'default',
                healthy: healthStatus === 'ready',
                healthReason:
                  healthStatus === 'ready' ? null : (item.health?.reason ?? '目录不可用'),
                runningProcs: item.running_procs ?? 0,
              };
            });
          } catch {
            return [];
          }
        }),
      );
      if (get().reqSeq !== reqId) return;
      set({ projects: batches.flat(), loading: false });
    } catch {
      if (get().reqSeq === reqId) set({ loading: false });
    }
  },
}));

/**
 * Single-source shared store hook listing online `workspace@1.0` nodes and all cloud-persisted
 * logical projects (`root` + `extra_dirs`). Deduplicates concurrent fetches and shares instant
 * updates across `BotSidebar`, `BotTopBarTitle`, `BotsView`, and `WorkspaceExtensionView`.
 */
export function useWorkspaceProjects(): {
  nodes: WorkspaceNodeInfo[];
  projects: WorkspaceProject[];
  loading: boolean;
  refresh: () => Promise<void>;
} {
  const controlServices = useHomieStore((s) => s.extensions.controlServices);
  const localExtId = useHomieStore((s) => s.workspace.extensionId);
  const activeMachine = useHomieStore((s) => s.machine.activeMachine);

  const projects = useWorkspaceProjectsStore((s) => s.projects);
  const loading = useWorkspaceProjectsStore((s) => s.loading);
  const lastScopeKey = useWorkspaceProjectsStore((s) => s.lastScopeKey);
  const fetchForNodes = useWorkspaceProjectsStore((s) => s.fetchForNodes);

  const nodes = useMemo<WorkspaceNodeInfo[]>(() => {
    const wsServices = controlServices.filter((svc) => svc.interface === 'workspace@1.0');
    const mapped = wsServices.map((svc) => {
      const isLocal =
        (localExtId !== null && svc.namespace === localExtId) ||
        svc.namespace.startsWith('ws-homie-');
      return {
        namespace: svc.namespace,
        isLocal,
        label: isLocal ? '本机' : svc.namespace === 'workspace' ? '云端' : svc.namespace,
      };
    });
    mapped.sort(
      (a, b) => Number(b.isLocal) - Number(a.isLocal) || a.namespace.localeCompare(b.namespace),
    );
    return mapped;
  }, [controlServices, localExtId]);

  const scopeKey = useMemo(
    () => `${activeMachine ?? 'none'}|${nodes.map((n) => n.namespace).join(',')}`,
    [activeMachine, nodes],
  );

  const signalPrefixes = useMemo(() => {
    const prefixes = new Set<string>(['workspace.']);
    for (const node of nodes) {
      prefixes.add(`${node.namespace}.`);
    }
    if (localExtId) {
      prefixes.add(`${localExtId}.`);
    }
    return Array.from(prefixes);
  }, [localExtId, nodes]);

  const refresh = useCallback(async () => {
    await fetchForNodes(scopeKey, nodes);
  }, [fetchForNodes, nodes, scopeKey]);

  useEffect(() => {
    if (lastScopeKey !== scopeKey) {
      void fetchForNodes(scopeKey, nodes);
    }
  }, [fetchForNodes, lastScopeKey, nodes, scopeKey]);

  useExtensionSignalRefresh(signalPrefixes, () => {
    void fetchForNodes(scopeKey, nodes);
  });

  return { nodes, projects, loading, refresh };
}
