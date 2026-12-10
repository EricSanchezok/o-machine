import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  ConfigIcon,
  FolderIcon,
  FolderOpenIcon,
  RefreshIcon,
  RpcIcon,
  ServerIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  EmptyState,
  IconButton,
  ScrollArea,
  SectionGroup,
  SettingRow,
  Switch,
} from '@/design/primitives';
import { DataTable, type HomieColumnDef } from '@/design/primitives/DataTable';
import { ExtensionConfigForm } from '@/features/extensions/ExtensionConfigForm';
import type { ExtensionViewProps } from '@/features/extensions/views/registry';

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
    cell: ({ row }) => (
      <Badge
        tone={
          row.original.state === 'running'
            ? 'ok'
            : row.original.state === 'killed'
              ? 'err'
              : 'neutral'
        }
      >
        {row.original.state}
      </Badge>
    ),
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
  const [configOpen, setConfigOpen] = useState(false);

  const loadWorkspaceData = useCallback(async () => {
    if (services.length === 0) {
      setWorkspaces([]);
      setProcs([]);
      return;
    }
    setLoading(true);
    try {
      const nextWorkspaces: MountedWorkspaceRow[] = [];
      const nextProcs: WorkspaceProcRow[] = [];

      await Promise.all(
        services.map(async (svc) => {
          try {
            const wsRes = await homieBridge.callExtensionControl({
              namespace: svc.namespace,
              action: 'workspace.list',
              payloadJson: '{}',
            });
            const parsed = JSON.parse(wsRes.payloadJson) as {
              workspaces?: Array<{
                workspace_id?: string;
                id?: string;
                name?: string;
                root?: string;
              }>;
            };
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
            const procRes = await homieBridge.callExtensionControl({
              namespace: svc.namespace,
              action: 'procs',
              payloadJson: '{}',
            });
            const parsed = JSON.parse(procRes.payloadJson) as {
              procs?: Array<{
                proc_id?: string;
                workspace_id?: string;
                state?: string;
                command?: string;
              }>;
            };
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

      setWorkspaces(nextWorkspaces);
      setProcs(nextProcs);
    } finally {
      setLoading(false);
    }
  }, [services]);

  useEffect(() => {
    void loadWorkspaceData();
  }, [loadWorkspaceData]);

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

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className="mx-auto max-w-4xl space-y-6 pb-4">
        <SectionGroup
          title="本机工作区伴随节点"
          description="将本机指定目录安全暴露给你的云端 O-Machine，随时随地协作读写"
          action={
            <div className="flex items-center gap-1.5">
              {extension && extension.management === 'supervised' ? (
                <Button size="sm" variant="soft" onClick={() => setConfigOpen(true)}>
                  <ConfigIcon className="h-3.5 w-3.5" />
                  <span>沙箱配置</span>
                </Button>
              ) : null}
              <IconButton
                label="刷新工作区状态"
                tooltipSide="bottom"
                disabled={loading}
                onClick={() => void loadWorkspaceData()}
              >
                <RefreshIcon className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
              </IconButton>
            </div>
          }
        >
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
                onCheckedChange={(enabled) =>
                  void configureWorkspace({ enabled, rootDir: workspace.rootDir })
                    .then(() => {
                      window.setTimeout(() => {
                        void refreshExtensions();
                      }, 800);
                    })
                    .catch((err) => toast.error(formatBridgeError(err)))
                }
              />
            </div>
          </SettingRow>
        </SectionGroup>

        {workspace.status === 'error' && workspace.lastError ? (
          <p className="rounded-md bg-err-wash px-3.5 py-2 text-xs text-err">
            {workspace.lastError}
          </p>
        ) : null}

        <SectionGroup
          title="在线挂载目录"
          description={`当前发现 ${services.length} 个在线工作区节点`}
        >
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
                  <span className="h-2 w-2 shrink-0 rounded-pill bg-ok" />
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

        <Dialog
          open={configOpen}
          onOpenChange={setConfigOpen}
          title="工作区沙箱配置"
          description="镜像源、OS 沙箱策略与进程配额"
        >
          {extension ? (
            <ExtensionConfigForm extensionId={extension.id} onSaved={() => setConfigOpen(false)} />
          ) : null}
        </Dialog>
      </div>
    </ScrollArea>
  );
}
