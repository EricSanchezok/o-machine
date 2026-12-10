import { useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type { ControlServiceItem, ExtensionHealth, ExtensionItem } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  ArrowRightIcon,
  CapabilitiesIcon,
  ConfigIcon,
  DiscoverIcon,
  FolderIcon,
  MoreIcon,
  RefreshIcon,
  RpcIcon,
  SearchIcon,
  TrashIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  EmptyState,
  IconButton,
  Input,
  Popover,
  ScrollArea,
  SegmentedTabs,
  Switch,
} from '@/design/primitives';
import { ExtensionConfigForm } from '@/features/extensions/ExtensionConfigForm';
import { ExtensionDevConsoleDialog } from '@/features/extensions/ExtensionDevConsoleDialog';
import {
  EXTENSION_L1_REGISTRY,
  formatFriendlyExtensionName,
  resolveSlotForExtension,
} from '@/features/extensions/views/registry';

function healthBadge(health: ExtensionHealth): {
  label: string;
  tone: 'ok' | 'warn' | 'err' | 'neutral';
} {
  switch (health) {
    case 'running':
      return { label: '运行中', tone: 'ok' };
    case 'needs_config':
      return { label: '待配置', tone: 'warn' };
    case 'needs_dependencies':
      return { label: '缺依赖', tone: 'warn' };
    case 'failed':
      return { label: '异常', tone: 'err' };
    case 'stopped':
      return { label: '已停用', tone: 'neutral' };
  }
}

const DISCOVER_CATEGORIES = ['全部', '工具协议', '记忆', '定时任务', '工作区'] as const;

export default function ExtensionsHubView() {
  const extensions = useHomieStore((s) => s.extensions);
  const workspace = useHomieStore((s) => s.workspace);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const refreshExtensions = useHomieStore((s) => s.refreshExtensions);
  const toggleExtension = useHomieStore((s) => s.toggleExtension);
  const reloadExtension = useHomieStore((s) => s.reloadExtension);
  const removeExtension = useHomieStore((s) => s.removeExtension);
  const configureWorkspace = useHomieStore((s) => s.configureWorkspace);

  const [hubTab, setHubTab] = useState<'installed' | 'discover'>('installed');
  const [query, setQuery] = useState('');
  const [discoverCategory, setDiscoverCategory] =
    useState<(typeof DISCOVER_CATEGORIES)[number]>('全部');
  const [refreshing, setRefreshing] = useState(false);

  const [configTarget, setConfigTarget] = useState<ExtensionItem | null>(null);
  const [devTarget, setDevTarget] = useState<{
    ext: ExtensionItem;
    services: ControlServiceItem[];
  } | null>(null);
  const [openMenuId, setOpenMenuId] = useState<string | null>(null);

  const filteredExtensions = useMemo(() => {
    const q = query.trim().toLowerCase();
    return extensions.extensions.filter((ext) => {
      if (!q) return true;
      const friendly = formatFriendlyExtensionName(ext).toLowerCase();
      return (
        friendly.includes(q) ||
        ext.id.toLowerCase().includes(q) ||
        ext.packageId.toLowerCase().includes(q) ||
        ext.provides.some((p) => p.toLowerCase().includes(q))
      );
    });
  }, [extensions.extensions, query]);

  async function handleRefresh() {
    setRefreshing(true);
    try {
      await refreshExtensions();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setRefreshing(false);
    }
  }

  async function handleToggle(ext: ExtensionItem, enabled: boolean) {
    try {
      await toggleExtension({ id: ext.id, enabled });
      toast.success(
        enabled
          ? `已启用 ${formatFriendlyExtensionName(ext)}`
          : `已停用 ${formatFriendlyExtensionName(ext)}`,
      );
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleReload(ext: ExtensionItem) {
    setOpenMenuId(null);
    try {
      await reloadExtension(ext.id);
      toast.success(`已重载 ${formatFriendlyExtensionName(ext)}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleRemove(ext: ExtensionItem) {
    setOpenMenuId(null);
    try {
      await removeExtension(ext.id);
      toast.success(`已卸载 ${formatFriendlyExtensionName(ext)}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className="mx-auto max-w-4xl space-y-5 pb-4">
        {/* Top Control Bar */}
        <div className="flex flex-wrap items-center justify-between gap-3">
          <SegmentedTabs
            value={hubTab}
            onValueChange={setHubTab}
            options={[
              {
                value: 'installed',
                label: '已安装',
                icon: <CapabilitiesIcon className="h-3.5 w-3.5" />,
                badge: (
                  <span className="font-mono text-2xs text-muted tabular-nums">
                    {extensions.extensions.length}
                  </span>
                ),
              },
              {
                value: 'discover',
                label: '发现扩展',
                icon: <DiscoverIcon className="h-3.5 w-3.5" />,
              },
            ]}
          />

          <div className="flex items-center gap-2">
            <div className="relative w-52">
              <SearchIcon className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
              <Input
                value={query}
                onChange={(ev) => setQuery(ev.target.value)}
                placeholder={hubTab === 'installed' ? '搜索已安装扩展…' : '搜索扩展市场…'}
                className="h-8 rounded-pill pl-8 text-xs"
              />
            </div>
            <IconButton
              label="刷新扩展列表"
              tooltipSide="bottom"
              disabled={refreshing}
              onClick={() => void handleRefresh()}
            >
              <RefreshIcon className={cn('h-3.5 w-3.5', refreshing && 'animate-spin')} />
            </IconButton>
          </div>
        </div>

        {hubTab === 'installed' ? (
          <div className="space-y-4">
            {/* Local Homie Workspace Quick Card */}
            <div className="homie-row-luminous flex flex-wrap items-center justify-between gap-3 rounded-lg px-4 py-3.5">
              <div className="flex min-w-0 items-center gap-3">
                <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-md bg-accent-wash text-accent">
                  <FolderIcon className="h-4.5 w-4.5" />
                </span>
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <p className="text-sm font-medium text-primary">本机工作区</p>
                    <Badge tone={workspace.enabled ? 'ok' : 'neutral'}>
                      {workspace.enabled ? '已挂载' : '未启用'}
                    </Badge>
                  </div>
                  <p className="mt-0.5 truncate font-mono text-2xs text-muted">
                    {workspace.rootDir ?? '让云端 Homie 安全读写本机指定目录'}
                  </p>
                </div>
              </div>

              <div className="flex shrink-0 items-center gap-2">
                <Button size="sm" variant="soft" onClick={() => setActiveTab('ext:workspace')}>
                  <span>管理工作区</span>
                  <ArrowRightIcon className="h-3 w-3" />
                </Button>
                <Switch
                  label="启用本机工作区"
                  checked={workspace.enabled}
                  onCheckedChange={(enabled) =>
                    void configureWorkspace({ enabled, rootDir: workspace.rootDir }).catch((err) =>
                      toast.error(formatBridgeError(err)),
                    )
                  }
                />
              </div>
            </div>

            {/* Cloud & External Mounted Extensions Grid */}
            {filteredExtensions.length === 0 ? (
              <EmptyState
                icon={<CapabilitiesIcon className="h-7 w-7" />}
                label={query.trim() ? '没有匹配的已安装扩展' : '远端 OMS 暂未安装扩展'}
                className="py-12"
              />
            ) : (
              <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
                {filteredExtensions.map((ext) => {
                  const slot = resolveSlotForExtension(ext, extensions.controlServices);
                  const Icon = slot?.icon ?? CapabilitiesIcon;
                  const badge = healthBadge(ext.health);
                  const friendlyName = formatFriendlyExtensionName(ext);
                  const ownedServices = extensions.controlServices.filter((svc) =>
                    ext.controlNamespaces.includes(svc.namespace),
                  );
                  const isSupervised = ext.management === 'supervised';

                  return (
                    <div
                      key={ext.id}
                      className="homie-row-luminous flex flex-col justify-between gap-3 rounded-lg p-4 transition-colors hover:bg-wash"
                    >
                      <div className="flex items-start justify-between gap-3">
                        <div className="flex min-w-0 items-start gap-3">
                          <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-md bg-wash text-secondary">
                            <Icon className="h-4.5 w-4.5" />
                          </span>
                          <div className="min-w-0">
                            <div className="flex flex-wrap items-center gap-1.5">
                              <h3 className="truncate text-sm font-medium text-primary">
                                {friendlyName}
                              </h3>
                              <Badge tone={badge.tone}>{badge.label}</Badge>
                            </div>
                            <p
                              title={ext.id}
                              className="mt-0.5 truncate font-mono text-2xs text-muted"
                            >
                              {ext.packageId} · v{ext.version}
                            </p>
                          </div>
                        </div>

                        {isSupervised ? (
                          <Switch
                            label={`启用 ${friendlyName}`}
                            checked={ext.enabled}
                            onCheckedChange={(checked) => void handleToggle(ext, checked)}
                          />
                        ) : (
                          <Badge tone="neutral">外部节点</Badge>
                        )}
                      </div>

                      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-hairline pt-2.5">
                        <div className="flex flex-wrap items-center gap-1">
                          {ext.provides.slice(0, 2).map((contract) => (
                            <span
                              key={contract}
                              className="rounded-pill bg-wash px-2 py-0.5 font-mono text-2xs text-muted"
                            >
                              {contract}
                            </span>
                          ))}
                        </div>

                        <div className="flex shrink-0 items-center gap-1">
                          {slot ? (
                            <Button
                              size="sm"
                              variant="soft"
                              onClick={() => setActiveTab(`ext:${slot.slotId}`)}
                            >
                              <span>打开</span>
                              <ArrowRightIcon className="h-3 w-3" />
                            </Button>
                          ) : null}

                          {isSupervised ? (
                            <Button size="sm" variant="ghost" onClick={() => setConfigTarget(ext)}>
                              <ConfigIcon className="h-3.5 w-3.5" />
                              <span>配置</span>
                            </Button>
                          ) : null}

                          <Popover
                            open={openMenuId === ext.id}
                            onOpenChange={(open) => setOpenMenuId(open ? ext.id : null)}
                            align="end"
                            className="w-40 space-y-0.5 p-1"
                            trigger={
                              <IconButton label="更多操作" tooltipSide="top" className="h-7 w-7">
                                <MoreIcon className="h-4 w-4" />
                              </IconButton>
                            }
                          >
                            {isSupervised ? (
                              <button
                                type="button"
                                onClick={() => void handleReload(ext)}
                                className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-secondary hover:bg-wash-hover hover:text-primary"
                              >
                                <RefreshIcon className="h-3.5 w-3.5" />
                                <span>重新加载</span>
                              </button>
                            ) : null}
                            <button
                              type="button"
                              onClick={() => {
                                setOpenMenuId(null);
                                setDevTarget({ ext, services: ownedServices });
                              }}
                              className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-secondary hover:bg-wash-hover hover:text-primary"
                            >
                              <RpcIcon className="h-3.5 w-3.5" />
                              <span>开发者调试</span>
                            </button>
                            {isSupervised ? (
                              <button
                                type="button"
                                onClick={() => void handleRemove(ext)}
                                className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-err hover:bg-err-wash"
                              >
                                <TrashIcon className="h-3.5 w-3.5" />
                                <span>卸载扩展</span>
                              </button>
                            ) : null}
                          </Popover>
                        </div>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        ) : (
          /* Clean Empty-Ready Discovery Foundation (zero fake mock extensions) */
          <div className="space-y-4">
            <div className="flex flex-wrap items-center gap-1.5">
              {DISCOVER_CATEGORIES.map((cat) => (
                <button
                  key={cat}
                  type="button"
                  onClick={() => setDiscoverCategory(cat)}
                  className={cn(
                    'cursor-pointer rounded-pill px-3 py-1 text-xs font-medium transition-colors',
                    discoverCategory === cat
                      ? 'homie-tactile-accent text-accent-fg'
                      : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                  )}
                >
                  {cat}
                </button>
              ))}
            </div>

            <div className="homie-row-luminous rounded-lg p-6">
              <EmptyState
                icon={<DiscoverIcon className="h-8 w-8" />}
                label="扩展市场底座已就绪，等待远端 OMS 接入扩展源索引"
                className="py-4"
              />
              <div className="mt-4 grid grid-cols-2 gap-2.5 sm:grid-cols-3 lg:grid-cols-5">
                {EXTENSION_L1_REGISTRY.map((slot) => {
                  const Icon = slot.icon;
                  return (
                    <div
                      key={slot.slotId}
                      className="flex flex-col items-center gap-1.5 rounded-md bg-wash px-3 py-3 text-center"
                    >
                      <Icon className="h-4.5 w-4.5 text-secondary" />
                      <span className="text-xs font-medium text-primary">{slot.label}</span>
                      <span className="font-mono text-2xs text-muted">{slot.matchInterface}</span>
                    </div>
                  );
                })}
              </div>
            </div>
          </div>
        )}

        {/* Universal Schema-Driven Extension Configuration Modal */}
        <Dialog
          open={configTarget !== null}
          onOpenChange={(open) => {
            if (!open) setConfigTarget(null);
          }}
          title={
            configTarget ? `扩展配置 · ${formatFriendlyExtensionName(configTarget)}` : '扩展配置'
          }
          description={configTarget ? `${configTarget.packageId} · 改动后热更新至 OMS` : undefined}
        >
          {configTarget ? (
            <ExtensionConfigForm
              extensionId={configTarget.id}
              onSaved={() => {
                void refreshExtensions();
                setConfigTarget(null);
              }}
            />
          ) : null}
        </Dialog>

        {/* Opt-in Developer Console Sheet (RPC + Signals + Logs) */}
        <ExtensionDevConsoleDialog
          open={devTarget !== null}
          onOpenChange={(open) => {
            if (!open) setDevTarget(null);
          }}
          extension={devTarget?.ext ?? null}
          services={devTarget?.services ?? []}
        />
      </div>
    </ScrollArea>
  );
}
