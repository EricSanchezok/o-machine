import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { FolderIcon, FolderOpenIcon, RpcIcon, ServerIcon } from '@/design/icons';
import {
  Badge,
  Button,
  EmptyState,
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

interface MountedWorkspaceRow {
  node: string;
  workspaceId: string;
  name: string;
  root: string;
}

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
 * unifies Homie's local opt-in workspace sidecar controls with live mounted workspaces and
 * running background processes queried cleanly over Control Plane RPCs.
 */
export default function WorkspaceExtensionView({ extension, services }: ExtensionViewProps) {
  const workspace = useHomieStore((s) => s.workspace);
  const configureWorkspace = useHomieStore((s) => s.configureWorkspace);
  const refreshExtensions = useHomieStore((s) => s.refreshExtensions);

  const [workspaces, setWorkspaces] = useState<MountedWorkspaceRow[]>([]);
  const [procs, setProcs] = useState<WorkspaceProcRow[]>([]);
  const [loading, setLoading] = useState(false);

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

  const loadWorkspaceData = useCallback(async () => {
    const reqId = ++reqIdRef.current;
    if (services.length === 0) {
      setWorkspaces([]);
      setProcs([]);
      setLoading(false);
      return;
    }
    setLoading(true);
    try {
      const nextWorkspaces: MountedWorkspaceRow[] = [];
      const nextProcs: WorkspaceProcRow[] = [];

      await Promise.all(
        services.map(async (svc) => {
          try {
            const parsed = await callExtensionJson<{
              workspaces?: Array<{
                workspace_id?: string;
                id?: string;
                name?: string;
                root?: string;
              }>;
            }>(svc.namespace, 'workspace.list');
            for (const item of parsed.workspaces ?? []) {
              nextWorkspaces.push({
                node: svc.namespace,
                workspaceId: item.workspace_id ?? item.id ?? 'default',
                name: item.name ?? item.workspace_id ?? 'default',
                root: item.root ?? '',
              });
            }
          } catch {
            // Non-fatal if a specific node lacks `workspace.list`.
          }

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
      setWorkspaces(nextWorkspaces);
      setProcs(nextProcs);
    } finally {
      if (reqId === reqIdRef.current) {
        setLoading(false);
      }
    }
  }, [services]);

  useEffect(() => {
    void loadWorkspaceData();
  }, [loadWorkspaceData]);

  useExtensionSignalRefresh(signalPrefixes, () => {
    void loadWorkspaceData();
  });

  async function handlePickDir() {
    try {
      const dir = await homieBridge.pickDirectory();
      if (!dir) return;
      await configureWorkspace({ enabled: workspace.enabled, rootDir: dir });
      toast.success('已更新本机工作区目录');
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
    <ExtensionPageShell
      extension={extension}
      toolbarLeft={
        <MetricStrip
          className="py-1.5"
          items={[
            { value: services.length, label: '在线节点' },
            { value: workspaces.length, label: '挂载目录' },
            { value: runningProcCount, label: '运行进程' },
          ]}
        />
      }
      onRefresh={() => void loadWorkspaceData()}
      refreshing={loading}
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
        <p className="rounded-md bg-err-wash px-3.5 py-2 text-xs text-err">{workspace.lastError}</p>
      ) : null}

      <SectionGroup title="在线挂载目录">
        {workspaces.length === 0 ? (
          <EmptyState
            icon={<ServerIcon className="h-6 w-6" />}
            label="暂无在线工作区目录"
            className="py-8"
          />
        ) : (
          workspaces.map((ws) => {
            const isLocalNode =
              (workspace.extensionId && ws.node === workspace.extensionId) ||
              ws.node.startsWith('ws-homie-');
            return (
              <div
                key={`${ws.node}-${ws.workspaceId}`}
                className="flex items-center justify-between gap-3 px-4 py-3"
              >
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <span className="truncate text-sm font-medium text-primary">{ws.name}</span>
                    <Badge tone={isLocalNode ? 'accent' : 'neutral'}>
                      {isLocalNode ? '本机' : '云端'}
                    </Badge>
                  </div>
                  <p className="mt-0.5 truncate font-mono text-2xs text-muted">{ws.root}</p>
                </div>
                <StatusDot tone="ok" />
              </div>
            );
          })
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
  );
}
