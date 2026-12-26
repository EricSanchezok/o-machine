import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { EditIcon, FolderIcon, FolderOpenIcon, RpcIcon, ServerIcon } from '@/design/icons';
import {
  Badge,
  Button,
  EmptyState,
  IconButton,
  SectionGroup,
  SettingRow,
  StatusDot,
  Switch,
} from '@/design/primitives';
import { DataTable, type HomieColumnDef } from '@/design/primitives/DataTable';
import {
  ExtensionPageShell,
  MetricStrip,
} from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';
import type { ExtensionViewProps } from '@/features/extensions/views/ExtensionViewHost';
import { AddProjectTrigger } from '@/features/workspace/AddProjectTrigger';
import { ProjectDialog } from '@/features/workspace/ProjectDialog';
import { useWorkspaceProjects, type WorkspaceProject } from '@/features/workspace/projects';

interface WorkspaceProcRow {
  node: string;
  procId: string;
  workspaceId: string;
  state: string;
  command: string;
}

function procStateMeta(state: string): { label: string; tone: 'ok' | 'err' | 'neutral' } {
  switch (state) {
    case 'running':
      return { label: '运行中', tone: 'ok' };
    case 'exited':
      return { label: '已退出', tone: 'neutral' };
    case 'killed':
      return { label: '已终止', tone: 'err' };
    case 'failed':
      return { label: '失败', tone: 'err' };
    default:
      return { label: state || '未知', tone: 'neutral' };
  }
}

const PROC_COLUMNS: HomieColumnDef<WorkspaceProcRow>[] = [
  {
    accessorKey: 'procId',
    header: '进程',
    cell: ({ row }) => (
      <span className="font-mono text-2xs font-medium text-primary">{row.original.procId}</span>
    ),
  },
  {
    accessorKey: 'node',
    header: '节点 / 目录',
    cell: ({ row }) => (
      <span className="font-mono text-2xs text-secondary">
        {row.original.node} / {row.original.workspaceId}
      </span>
    ),
  },
  {
    accessorKey: 'state',
    header: '状态',
    cell: ({ row }) => {
      const meta = procStateMeta(row.original.state);
      return <Badge tone={meta.tone}>{meta.label}</Badge>;
    },
  },
  {
    accessorKey: 'command',
    header: '命令',
    cell: ({ row }) => (
      <span className="block max-w-[280px] truncate font-mono text-2xs text-secondary">
        {row.original.command}
      </span>
    ),
  },
];

/**
 * First-party L1 view for O-Machine's `workspace@1.0` contract:
 * unifies Homie's local opt-in workspace sidecar controls with shared `useWorkspaceProjects()`
 * project management and cross-node background process monitoring.
 */
export default function WorkspaceExtensionView({ extension, services }: ExtensionViewProps) {
  const workspace = useHomieStore((s) => s.workspace);
  const configureWorkspace = useHomieStore((s) => s.configureWorkspace);
  const refreshExtensions = useHomieStore((s) => s.refreshExtensions);

  const {
    nodes,
    projects,
    loading: projectsLoading,
    refresh: refreshProjects,
  } = useWorkspaceProjects();

  const [procs, setProcs] = useState<WorkspaceProcRow[]>([]);
  const [procsLoading, setProcsLoading] = useState(false);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [dialogRemoteOnly, setDialogRemoteOnly] = useState(false);
  const [editingProject, setEditingProject] = useState<WorkspaceProject | null>(null);

  const reqIdRef = useRef(0);
  const refreshTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      reqIdRef.current += 1;
      if (refreshTimerRef.current !== null) {
        window.clearTimeout(refreshTimerRef.current);
      }
    };
  }, []);

  const signalPrefixes = useMemo(() => {
    const prefixes = new Set<string>(['workspace.']);
    for (const svc of services) {
      prefixes.add(`${svc.namespace}.`);
    }
    if (workspace.extensionId) {
      prefixes.add(`${workspace.extensionId}.`);
    }
    return Array.from(prefixes);
  }, [services, workspace.extensionId]);

  const loadProcs = useCallback(async () => {
    const reqId = ++reqIdRef.current;
    if (services.length === 0) {
      setProcs([]);
      setProcsLoading(false);
      return;
    }
    setProcsLoading(true);
    try {
      const nextProcs: WorkspaceProcRow[] = [];
      await Promise.all(
        services.map(async (svc) => {
          try {
            const parsed = await callExtensionJson<{
              procs?: Array<{
                proc_id?: string;
                workspace_id?: string;
                state?: string;
                command?: string;
              }>;
            }>(svc.namespace, 'procs');
            for (const p of parsed.procs ?? []) {
              nextProcs.push({
                node: svc.namespace,
                procId: p.proc_id ?? '?',
                workspaceId: p.workspace_id ?? 'default',
                state: p.state ?? 'unknown',
                command: p.command ?? '',
              });
            }
          } catch {
            // Non-fatal if a specific node has no procs endpoint.
          }
        }),
      );
      if (reqId !== reqIdRef.current) return;
      setProcs(nextProcs);
    } finally {
      if (reqId === reqIdRef.current) {
        setProcsLoading(false);
      }
    }
  }, [services]);

  useEffect(() => {
    void loadProcs();
  }, [loadProcs]);

  useExtensionSignalRefresh(signalPrefixes, () => {
    void loadProcs();
  });

  async function handleRefreshAll() {
    await Promise.all([refreshProjects(), loadProcs()]);
  }

  async function handlePickDir() {
    try {
      const dir = await homieBridge.pickDirectory({
        title: '选择本机默认工作目录',
        defaultPath: workspace.rootDir ?? undefined,
      });
      if (!dir) return;
      await configureWorkspace({ enabled: workspace.enabled, rootDir: dir });
      toast.success('已更新本机默认目录');
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  function handleToggleLocal(enabled: boolean) {
    void configureWorkspace({ enabled, rootDir: workspace.rootDir })
      .then(() => {
        if (refreshTimerRef.current !== null) {
          window.clearTimeout(refreshTimerRef.current);
        }
        refreshTimerRef.current = window.setTimeout(() => {
          refreshTimerRef.current = null;
          void refreshExtensions();
        }, 800);
      })
      .catch((err) => toast.error(formatBridgeError(err)));
  }

  const runningProcCount = procs.filter((p) => p.state === 'running').length;

  return (
    <>
      <ExtensionPageShell
        extension={extension}
        toolbarLeft={
          <MetricStrip
            className="py-1.5"
            items={[
              { value: nodes.length, label: '在线节点' },
              { value: projects.length, label: '挂载项目' },
              { value: runningProcCount, label: '运行进程' },
            ]}
          />
        }
        toolbarActions={
          <AddProjectTrigger
            variant="button"
            nodes={nodes}
            existingProjects={projects}
            onLocalPicked={() => void refreshProjects()}
            onOpenRemoteDialog={() => {
              setEditingProject(null);
              setDialogRemoteOnly(true);
              setDialogOpen(true);
            }}
          />
        }
        onRefresh={() => void handleRefreshAll()}
        refreshing={projectsLoading || procsLoading}
        configDialogDescription="镜像源、沙箱策略与进程配额"
      >
        <SectionGroup title="本机工作区">
          <SettingRow
            icon={<FolderIcon className="h-4 w-4 text-accent" />}
            label="启用本机工作区"
            description={workspace.rootDir ?? '尚未选择目录'}
          >
            <div className="flex items-center gap-2">
              <Button size="sm" variant="soft" onClick={() => void handlePickDir()}>
                <FolderOpenIcon className="h-3.5 w-3.5" />
                <span>选择目录</span>
              </Button>
              <Switch
                label="启用本机工作区"
                checked={workspace.enabled}
                onCheckedChange={handleToggleLocal}
              />
            </div>
          </SettingRow>
        </SectionGroup>

        {workspace.status === 'error' && workspace.lastError ? (
          <p className="rounded-md bg-err-wash px-3.5 py-2 text-xs text-err">
            {formatBridgeError(workspace.lastError, '工作区无法启动，请检查目录和访问权限。')}
          </p>
        ) : null}

        <SectionGroup title="在线挂载项目">
          {projects.length === 0 ? (
            <EmptyState
              icon={<ServerIcon className="h-6 w-6" />}
              label="暂无在线工作区项目"
              className="py-8"
            />
          ) : (
            projects.map((proj) => (
              <div
                key={`${proj.node}-${proj.workspaceId}`}
                className="flex items-center justify-between gap-3 px-4 py-3"
              >
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <span className="truncate text-sm font-medium text-primary">{proj.name}</span>
                    <Badge tone={proj.isLocal ? 'accent' : 'neutral'}>{proj.nodeLabel}</Badge>
                    {proj.extraDirs.length > 0 ? (
                      <Badge tone="neutral">+{proj.extraDirs.length} 目录</Badge>
                    ) : null}
                  </div>
                  <p className="mt-0.5 truncate font-mono text-2xs text-muted">{proj.root}</p>
                </div>
                <div className="flex shrink-0 items-center gap-2">
                  <StatusDot
                    tone={proj.healthy ? 'ok' : 'err'}
                    tooltip={proj.healthReason ?? undefined}
                  />
                  <IconButton
                    label="编辑项目"
                    tooltipSide="left"
                    onClick={() => {
                      setEditingProject(proj);
                      setDialogRemoteOnly(false);
                      setDialogOpen(true);
                    }}
                    className="h-7 w-7"
                  >
                    <EditIcon className="h-3.5 w-3.5" />
                  </IconButton>
                </div>
              </div>
            ))
          )}
        </SectionGroup>

        <div className="space-y-2">
          <h2 className="px-1 text-xs font-semibold text-secondary">后台进程</h2>
          <DataTable
            data={procs}
            columns={PROC_COLUMNS}
            searchPlaceholder="按进程 ID、目录或命令筛选…"
            filterRow={(row, q) =>
              row.procId.toLowerCase().includes(q) ||
              row.command.toLowerCase().includes(q) ||
              row.workspaceId.toLowerCase().includes(q)
            }
            emptyIcon={<RpcIcon className="h-6 w-6" />}
            emptyLabel="当前没有运行或近期退出的进程"
          />
        </div>
      </ExtensionPageShell>

      <ProjectDialog
        open={dialogOpen}
        onOpenChange={setDialogOpen}
        nodes={nodes}
        existingProjects={projects}
        editing={editingProject}
        remoteOnly={dialogRemoteOnly}
        onSaved={() => void refreshProjects()}
        onRemoved={() => void refreshProjects()}
      />
    </>
  );
}
