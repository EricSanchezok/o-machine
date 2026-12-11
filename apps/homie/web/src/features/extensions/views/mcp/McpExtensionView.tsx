import { useCallback, useEffect, useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import {
  AclShieldIcon,
  ExportIcon,
  KeyIcon,
  LockIcon,
  McpIcon,
  PlusIcon,
  RefreshIcon,
  WarningIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  EmptyState,
  FilterChips,
  Skeleton,
  StatusDot,
  Switch,
} from '@/design/primitives';
import {
  ExtensionPageShell,
  MetricStrip,
  type MetricStripItem,
} from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';
import { McpAddDialog } from '@/features/extensions/views/mcp/McpAddDialog';
import { McpAuthDialog, McpExportDialog } from '@/features/extensions/views/mcp/McpDialogs';
import { McpServerSheet } from '@/features/extensions/views/mcp/McpServerSheet';
import {
  MCP_STATE_META,
  type McpListResponse,
  type McpServerActionResponse,
  type McpServerSummary,
  type McpStatusReport,
} from '@/features/extensions/views/mcp/types';
import type { ExtensionViewProps } from '@/features/extensions/views/registry';

type ServerFilter = 'all' | 'ready' | 'attention' | 'disabled';

function needsAttention(server: McpServerSummary): boolean {
  return (
    server.state === 'needs_auth' ||
    server.state === 'pin_mismatch' ||
    server.state === 'degraded' ||
    server.state === 'circuit_open' ||
    server.pin_status === 'drift_warned' ||
    server.pin_status === 'drift_blocked'
  );
}

/**
 * First-party L1 view for O-Machine's `mcp@1.0` contract.
 * Keeps the main viewport focused on calm server cards + actionable remediation banners, with
 * zero-friction smart-paste import, right-slide tool/config inspector, and one-click loopback OAuth.
 */
export default function McpExtensionView({ extension, services }: ExtensionViewProps) {
  const primaryNamespace = services[0]?.namespace ?? null;

  const [status, setStatus] = useState<McpStatusReport | null>(null);
  const [servers, setServers] = useState<McpServerSummary[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [refreshTick, setRefreshTick] = useState(0);

  const [filter, setFilter] = useState<ServerFilter>('all');
  const [togglingName, setTogglingName] = useState<string | null>(null);
  const [actionBusyName, setActionBusyName] = useState<string | null>(null);

  // Overlays
  const [addOpen, setAddOpen] = useState(false);
  const [exportOpen, setExportOpen] = useState(false);
  const [inspectServer, setInspectServer] = useState<string | null>(null);
  const [authServer, setAuthServer] = useState<string | null>(null);

  const loadFleet = useCallback(
    async (silent = false) => {
      if (!primaryNamespace) {
        setStatus(null);
        setServers([]);
        setLoading(false);
        return;
      }
      if (!silent) setRefreshing(true);
      try {
        const [statusRes, listRes] = await Promise.all([
          callExtensionJson<McpStatusReport>(primaryNamespace, 'status'),
          callExtensionJson<McpListResponse>(primaryNamespace, 'list'),
        ]);
        setStatus(statusRes);
        setServers(listRes.servers);
      } catch (err) {
        if (!silent) toast.error(formatBridgeError(err));
      } finally {
        setLoading(false);
        setRefreshing(false);
      }
    },
    [primaryNamespace],
  );

  useEffect(() => {
    void loadFleet(false);
  }, [loadFleet]);

  const triggerRefresh = useCallback(() => {
    void loadFleet(true);
    setRefreshTick((t) => t + 1);
  }, [loadFleet]);

  useExtensionSignalRefresh('mcp.', triggerRefresh);

  const counts = useMemo(() => {
    let ready = 0;
    let attention = 0;
    let disabled = 0;
    for (const s of servers) {
      if (s.state === 'ready') ready += 1;
      if (s.state === 'disabled') disabled += 1;
      if (needsAttention(s)) attention += 1;
    }
    return { all: servers.length, ready, attention, disabled };
  }, [servers]);

  const visibleServers = useMemo(() => {
    if (filter === 'all') return servers;
    if (filter === 'ready') return servers.filter((s) => s.state === 'ready');
    if (filter === 'disabled') return servers.filter((s) => s.state === 'disabled');
    return servers.filter(needsAttention);
  }, [filter, servers]);

  async function handleToggleEnabled(server: McpServerSummary, nextEnabled: boolean) {
    if (!primaryNamespace || togglingName) return;
    setTogglingName(server.name);
    try {
      await callExtensionJson<McpServerActionResponse>(primaryNamespace, 'set_enabled', {
        name: server.name,
        enabled: nextEnabled,
      });
      triggerRefresh();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setTogglingName(null);
    }
  }

  async function handleQuickPinAccept(name: string) {
    if (!primaryNamespace || actionBusyName) return;
    setActionBusyName(name);
    try {
      await callExtensionJson<McpServerActionResponse>(primaryNamespace, 'pin_accept', { name });
      toast.success(`已信任 ${name} 新工具清单`);
      triggerRefresh();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setActionBusyName(null);
    }
  }

  async function handleQuickReconnect(name: string) {
    if (!primaryNamespace || actionBusyName) return;
    setActionBusyName(name);
    try {
      await callExtensionJson<McpServerActionResponse>(primaryNamespace, 'reconnect', { name });
      toast.success(`已触发 ${name} 重连`);
      triggerRefresh();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setActionBusyName(null);
    }
  }

  if (!primaryNamespace) {
    return (
      <ExtensionPageShell extension={extension}>
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<McpIcon className="h-7 w-7" />}
            label="MCP 扩展暂未上线，请在扩展中心检查状态"
            className="py-16"
          />
        </div>
      </ExtensionPageShell>
    );
  }

  const metricItems: MetricStripItem[] = [
    { label: '服务', value: status?.counts.total ?? servers.length },
    { label: '已连接', value: status?.counts.ready ?? counts.ready },
    { label: '工具', value: status?.total_tools ?? 0 },
  ];
  if ((status?.total_skills ?? 0) > 0) {
    metricItems.push({ label: '远端技能', value: status?.total_skills ?? 0 });
  }

  const attentionList = status?.attention ?? [];

  return (
    <ExtensionPageShell
      extension={extension}
      toolbarLeft={
        <FilterChips
          value={filter}
          onValueChange={setFilter}
          options={[
            { value: 'all', label: '全部', count: counts.all },
            { value: 'ready', label: '已连接', count: counts.ready },
            { value: 'attention', label: '需处理', count: counts.attention },
            { value: 'disabled', label: '已停用', count: counts.disabled },
          ]}
        />
      }
      toolbarActions={
        <Button size="sm" variant="primary" onClick={() => setAddOpen(true)}>
          <PlusIcon className="h-3.5 w-3.5" />
          <span>添加服务</span>
        </Button>
      }
      onRefresh={() => void loadFleet(false)}
      refreshing={refreshing}
      onConfigSaved={triggerRefresh}
      overflowMenu={(close) => (
        <>
          <button
            type="button"
            onClick={() => {
              close();
              setExportOpen(true);
            }}
            className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-secondary outline-none hover:bg-wash-hover hover:text-primary"
          >
            <ExportIcon className="h-3.5 w-3.5" />
            <span>导出配置</span>
          </button>
          <button
            type="button"
            disabled={refreshing}
            onClick={() => {
              close();
              void loadFleet(false);
            }}
            className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-secondary outline-none hover:bg-wash-hover hover:text-primary disabled:opacity-50"
          >
            <RefreshIcon className="h-3.5 w-3.5" />
            <span>刷新列表</span>
          </button>
        </>
      )}
    >
      {/* Calm single-line fleet summary */}
      <MetricStrip items={metricItems} />

      {/* Actionable attention callout when any server requires OAuth, pin trust, or recovery */}
      {attentionList.length > 0 ? (
        <section className="space-y-1.5">
          {attentionList.map((item) => {
            const isAuth = item.state === 'needs_auth';
            const isPin =
              item.state === 'pin_mismatch' ||
              item.pin_status === 'drift_blocked' ||
              item.pin_status === 'drift_warned';
            return (
              <div
                key={item.server}
                className={cn(
                  'flex flex-wrap items-center justify-between gap-2.5 rounded-md px-3.5 py-2.5 text-xs',
                  item.state === 'pin_mismatch' || item.state === 'circuit_open'
                    ? 'bg-err-wash text-err'
                    : 'bg-warn-wash text-warn',
                )}
              >
                <div className="flex min-w-0 items-center gap-2">
                  <WarningIcon className="h-4 w-4 shrink-0" />
                  <span className="font-mono font-medium">{item.server}</span>
                  <span className="truncate opacity-90">{item.reason}</span>
                </div>
                <div className="flex shrink-0 items-center gap-1.5">
                  {isAuth ? (
                    <Button size="sm" variant="soft" onClick={() => setAuthServer(item.server)}>
                      <KeyIcon className="h-3.5 w-3.5" />
                      <span>去授权</span>
                    </Button>
                  ) : isPin ? (
                    <Button
                      size="sm"
                      variant="soft"
                      disabled={actionBusyName === item.server}
                      onClick={() => void handleQuickPinAccept(item.server)}
                    >
                      <AclShieldIcon className="h-3.5 w-3.5" />
                      <span>确认信任</span>
                    </Button>
                  ) : (
                    <Button
                      size="sm"
                      variant="soft"
                      disabled={actionBusyName === item.server}
                      onClick={() => void handleQuickReconnect(item.server)}
                    >
                      <RefreshIcon className="h-3.5 w-3.5" />
                      <span>重连</span>
                    </Button>
                  )}
                </div>
              </div>
            );
          })}
        </section>
      ) : null}

      {/* Main server list */}
      {loading ? (
        <div className="space-y-2.5">
          <Skeleton className="h-16 w-full rounded-md" />
          <Skeleton className="h-16 w-full rounded-md" />
          <Skeleton className="h-16 w-full rounded-md" />
        </div>
      ) : visibleServers.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<McpIcon className="h-7 w-7" />}
            label={servers.length === 0 ? '暂无 MCP 服务' : '当前筛选下没有 MCP 服务'}
            action={
              servers.length === 0 ? (
                <Button size="sm" variant="primary" onClick={() => setAddOpen(true)}>
                  <PlusIcon className="h-3.5 w-3.5" />
                  <span>添加服务</span>
                </Button>
              ) : (
                <Button size="sm" variant="soft" onClick={() => setFilter('all')}>
                  查看全部
                </Button>
              )
            }
            className="py-14"
          />
        </div>
      ) : (
        <div className="space-y-2">
          {visibleServers.map((server) => {
            const meta = MCP_STATE_META[server.state];
            const isDrift =
              server.pin_status === 'drift_blocked' || server.pin_status === 'drift_warned';
            const sublineMeta: string[] = [];
            if (server.tools_count > 0 || server.state === 'ready') {
              sublineMeta.push(`${server.tools_count} 工具`);
            }
            if (server.skills_count > 0) {
              sublineMeta.push(`${server.skills_count} 技能`);
            }

            return (
              <div
                key={server.name}
                className="homie-row-luminous flex items-center justify-between gap-3 rounded-md px-4 py-3 transition-colors"
              >
                <button
                  type="button"
                  onClick={() => setInspectServer(server.name)}
                  className="flex min-w-0 flex-1 cursor-pointer items-center gap-3 text-left outline-none"
                >
                  <StatusDot tone={meta.dotTone} tooltip={meta.label} />
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span
                        className={cn(
                          'truncate text-sm font-medium',
                          server.enabled ? 'text-primary' : 'text-muted',
                        )}
                      >
                        {server.name}
                      </span>
                      <Badge tone="neutral" className="font-mono text-2xs uppercase">
                        {server.transport_kind}
                      </Badge>
                      {server.has_oauth_tokens ? (
                        <LockIcon className="h-3.5 w-3.5 text-ok" aria-label="已授权 OAuth" />
                      ) : null}
                      {server.state !== 'ready' && server.state !== 'disabled' ? (
                        <Badge tone={meta.badgeTone} className="text-2xs">
                          {meta.label}
                        </Badge>
                      ) : null}
                    </div>
                    <div className="mt-0.5 flex items-center gap-1.5 text-xs text-muted">
                      <span className="truncate font-mono">{server.target}</span>
                      {sublineMeta.length > 0 ? (
                        <>
                          <span aria-hidden="true">·</span>
                          <span className="shrink-0 tabular-nums">{sublineMeta.join(' · ')}</span>
                        </>
                      ) : null}
                    </div>
                  </div>
                </button>

                <div className="flex shrink-0 items-center gap-2">
                  {server.state === 'needs_auth' ? (
                    <Button size="sm" variant="soft" onClick={() => setAuthServer(server.name)}>
                      授权
                    </Button>
                  ) : isDrift ? (
                    <Button
                      size="sm"
                      variant="soft"
                      disabled={actionBusyName === server.name}
                      onClick={() => void handleQuickPinAccept(server.name)}
                    >
                      信任
                    </Button>
                  ) : server.state === 'circuit_open' || server.state === 'degraded' ? (
                    <Button
                      size="sm"
                      variant="soft"
                      disabled={actionBusyName === server.name}
                      onClick={() => void handleQuickReconnect(server.name)}
                    >
                      重连
                    </Button>
                  ) : null}

                  <Switch
                    checked={server.enabled}
                    disabled={togglingName === server.name}
                    onCheckedChange={(checked) => void handleToggleEnabled(server, checked)}
                    label={`开关 MCP 服务 ${server.name}`}
                  />
                </div>
              </div>
            );
          })}
        </div>
      )}

      {/* Modals & Right-Slide Inspector */}
      <McpAddDialog
        open={addOpen}
        onOpenChange={setAddOpen}
        namespace={primaryNamespace}
        existingNames={servers.map((s) => s.name)}
        onSaved={(needsAuthName) => {
          triggerRefresh();
          if (needsAuthName) {
            setAuthServer(needsAuthName);
          }
        }}
      />

      <McpServerSheet
        namespace={primaryNamespace}
        serverName={inspectServer}
        refreshTick={refreshTick}
        onClose={() => setInspectServer(null)}
        onMutated={triggerRefresh}
        onOpenAuth={(name) => setAuthServer(name)}
      />

      <McpAuthDialog
        serverName={authServer}
        namespace={primaryNamespace}
        onClose={() => setAuthServer(null)}
        onCompleted={triggerRefresh}
      />

      <McpExportDialog
        open={exportOpen}
        onOpenChange={setExportOpen}
        namespace={primaryNamespace}
      />
    </ExtensionPageShell>
  );
}
