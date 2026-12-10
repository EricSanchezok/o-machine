import { useCallback, useEffect, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type {
  OracleOrigin,
  OracleProviderItem,
  OracleRouteItem,
  OracleSnapshot,
  OracleWireProtocol,
} from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  CheckCircleIcon,
  KeyIcon,
  ModelsIcon,
  PlusIcon,
  RefreshIcon,
  RouteIcon,
  ServerIcon,
  TrashIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  EmptyState,
  IconButton,
  ScrollArea,
  SectionGroup,
  Skeleton,
} from '@/design/primitives';
import { ProviderEditorDialog } from '@/features/models/ProviderEditorDialog';
import { RouteEditorDialog } from '@/features/models/RouteEditorDialog';

function protocolLabel(protocol: OracleWireProtocol): string {
  switch (protocol) {
    case 'open_ai_chat':
      return 'OpenAI Chat';
    case 'open_ai_responses':
      return 'OpenAI Responses';
    case 'anthropic':
      return 'Anthropic';
    case 'gemini':
      return 'Gemini';
  }
}

function originLabel(origin: OracleOrigin): string {
  switch (origin) {
    case 'managed':
      return '托管';
    case 'config':
      return '配置';
    case 'env':
      return '环境';
  }
}

export default function ModelsView() {
  const connection = useHomieStore((s) => s.machine.connection);
  const activeMachine = useHomieStore((s) => s.machine.activeMachine);
  const [snapshot, setSnapshot] = useState<OracleSnapshot | null>(null);
  const [loading, setLoading] = useState(false);
  const [probingAlias, setProbingAlias] = useState<string | null>(null);

  const [providerDialogOpen, setProviderDialogOpen] = useState(false);
  const [editingProvider, setEditingProvider] = useState<OracleProviderItem | null>(null);

  const [routeDialogOpen, setRouteDialogOpen] = useState(false);
  const [editingRoute, setEditingRoute] = useState<OracleRouteItem | null>(null);

  const loadSnapshot = useCallback(async () => {
    if (connection !== 'connected' || !activeMachine) {
      setSnapshot(null);
      return;
    }
    setLoading(true);
    try {
      const data = await homieBridge.getOracleSnapshot();
      setSnapshot(data);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setLoading(false);
    }
  }, [activeMachine, connection]);

  useEffect(() => {
    void loadSnapshot();
  }, [loadSnapshot]);

  async function handleDeleteProvider(id: string) {
    try {
      const updated = await homieBridge.deleteOracleProvider(id);
      setSnapshot(updated);
      toast.success(`已停用 / 删除 ${id}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleResetProvider(id: string) {
    try {
      const updated = await homieBridge.resetOracleProvider(id);
      setSnapshot(updated);
      toast.success(`已恢复 ${id} 初始配置`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleDeleteRoute(alias: string) {
    try {
      const updated = await homieBridge.deleteOracleRoute(alias);
      setSnapshot(updated);
      toast.success(`已移除路由 ${alias}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleProbeRoute(alias: string) {
    setProbingAlias(alias);
    try {
      const report = await homieBridge.probeOracle({
        model: alias,
        draftProtocol: null,
        draftBaseUrl: null,
        draftApiKey: null,
        reuseSecretsFromProvider: null,
      });
      toast.success(
        `${alias} 正常 · ${report.provider}/${report.model} (${report.ttftMs ?? report.latencyMs}ms)`,
      );
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setProbingAlias(null);
    }
  }

  if (connection !== 'connected') {
    return (
      <EmptyState
        icon={<ModelsIcon className="h-8 w-8" />}
        label="连接 O-Machine 服务器后管理模型供应商与容灾路由"
        className="h-full"
      />
    );
  }

  const providers = snapshot?.providers ?? [];
  const routes = snapshot?.routes ?? [];

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className="mx-auto max-w-4xl space-y-6 pb-4">
        {/* Providers Section */}
        <SectionGroup
          title="模型供应商"
          description="热更新远端 OMS 的 Oracle 供应商与加密 API 密钥"
          action={
            <div className="flex items-center gap-1.5">
              <IconButton
                label="刷新"
                tooltipSide="bottom"
                disabled={loading}
                onClick={() => void loadSnapshot()}
              >
                <RefreshIcon className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
              </IconButton>
              <Button
                variant="primary"
                size="sm"
                onClick={() => {
                  setEditingProvider(null);
                  setProviderDialogOpen(true);
                }}
              >
                <PlusIcon className="h-3.5 w-3.5" />
                <span>添加供应商</span>
              </Button>
            </div>
          }
        >
          {loading && !snapshot ? (
            <div className="space-y-2 p-4">
              <Skeleton className="h-12" />
              <Skeleton className="h-12" />
            </div>
          ) : providers.length === 0 ? (
            <EmptyState
              icon={<ServerIcon className="h-6 w-6" />}
              label="尚未配置任何模型供应商"
              className="py-10"
            />
          ) : (
            providers.map((item) => (
              <div
                key={item.id}
                className="flex flex-wrap items-center justify-between gap-3 px-4 py-3 transition-colors hover:bg-wash"
              >
                <div className="min-w-0 flex-1 space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span
                      className={cn(
                        'h-2 w-2 shrink-0 rounded-pill',
                        item.enabled ? 'bg-ok' : 'bg-muted',
                      )}
                    />
                    <span className="text-sm font-medium text-primary">{item.id}</span>
                    <Badge tone="neutral">{protocolLabel(item.protocol)}</Badge>
                    <Badge tone="neutral">{originLabel(item.origin)}</Badge>
                    {item.hasApiKey ? (
                      <Badge tone="ok">
                        <KeyIcon className="h-2.5 w-2.5" />
                        <span>已设密钥</span>
                      </Badge>
                    ) : (
                      <Badge tone="warn">未设密钥</Badge>
                    )}
                  </div>
                  <p className="truncate font-mono text-2xs text-muted">
                    {item.baseUrl}
                    {item.catalogModelCount > 0 ? ` · ${item.catalogModelCount} 个目录模型` : ''}
                  </p>
                </div>

                <div className="flex shrink-0 items-center gap-1.5">
                  <Button
                    variant="soft"
                    size="sm"
                    onClick={() => {
                      setEditingProvider(item);
                      setProviderDialogOpen(true);
                    }}
                  >
                    编辑
                  </Button>
                  {item.overridden ? (
                    <Button
                      variant="ghost"
                      size="sm"
                      onClick={() => void handleResetProvider(item.id)}
                    >
                      重置
                    </Button>
                  ) : null}
                  <IconButton
                    label="删除供应商"
                    tooltipSide="left"
                    onClick={() => void handleDeleteProvider(item.id)}
                    className="h-7 w-7 hover:text-err"
                  >
                    <TrashIcon className="h-3.5 w-3.5" />
                  </IconButton>
                </div>
              </div>
            ))
          )}
        </SectionGroup>

        {/* Failover Routes Section */}
        <SectionGroup
          title="模型路由别名"
          description="为前台和分身指定主模型与自动容灾降级顺序"
          action={
            <Button
              variant="soft"
              size="sm"
              onClick={() => {
                setEditingRoute(null);
                setRouteDialogOpen(true);
              }}
            >
              <PlusIcon className="h-3.5 w-3.5" />
              <span>新增路由</span>
            </Button>
          }
        >
          {routes.length === 0 ? (
            <EmptyState
              icon={<RouteIcon className="h-6 w-6" />}
              label="暂无自定义容灾路由"
              className="py-10"
            />
          ) : (
            routes.map((route) => (
              <div
                key={route.alias}
                className="flex flex-wrap items-center justify-between gap-3 px-4 py-3 transition-colors hover:bg-wash"
              >
                <div className="min-w-0 flex-1 space-y-1.5">
                  <div className="flex items-center gap-2">
                    <span className="font-mono text-sm font-semibold text-primary">
                      {route.alias}
                    </span>
                    <Badge tone={route.enabled ? 'ok' : 'neutral'}>
                      {route.enabled ? '生效中' : '已停用'}
                    </Badge>
                    <Badge tone="neutral">{originLabel(route.origin)}</Badge>
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5">
                    {route.targets.map((target, idx) => (
                      <span
                        key={`${route.alias}:${target.provider}:${target.model}`}
                        className="inline-flex items-center gap-1 rounded-pill bg-wash px-2.5 py-0.5 font-mono text-2xs text-secondary"
                      >
                        <span className="text-muted">#{idx + 1}</span>
                        <span className="text-primary">{target.provider}</span>
                        <span className="text-muted">/</span>
                        <span>{target.model}</span>
                      </span>
                    ))}
                  </div>
                </div>

                <div className="flex shrink-0 items-center gap-1.5">
                  <Button
                    variant="soft"
                    size="sm"
                    disabled={probingAlias === route.alias}
                    onClick={() => void handleProbeRoute(route.alias)}
                  >
                    <CheckCircleIcon className="h-3.5 w-3.5" />
                    <span>{probingAlias === route.alias ? '探测中…' : '探测'}</span>
                  </Button>
                  <Button
                    variant="soft"
                    size="sm"
                    onClick={() => {
                      setEditingRoute(route);
                      setRouteDialogOpen(true);
                    }}
                  >
                    编辑
                  </Button>
                  <IconButton
                    label="删除路由"
                    tooltipSide="left"
                    onClick={() => void handleDeleteRoute(route.alias)}
                    className="h-7 w-7 hover:text-err"
                  >
                    <TrashIcon className="h-3.5 w-3.5" />
                  </IconButton>
                </div>
              </div>
            ))
          )}
        </SectionGroup>

        <ProviderEditorDialog
          open={providerDialogOpen}
          onOpenChange={setProviderDialogOpen}
          editing={editingProvider}
          onSaved={setSnapshot}
        />

        <RouteEditorDialog
          open={routeDialogOpen}
          onOpenChange={setRouteDialogOpen}
          editing={editingRoute}
          providers={providers}
          onSaved={setSnapshot}
        />
      </div>
    </ScrollArea>
  );
}
