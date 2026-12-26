import { useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type {
  ControlServiceItem,
  ExtensionHealth,
  ExtensionItem,
  LocalWorkspaceStatus,
} from '@/bridge/generated';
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
  Button,
  ConfirmDialog,
  EmptyState,
  IconButton,
  Input,
  MenuItem,
  Popover,
  ScrollArea,
  SegmentedTabs,
  StatusDot,
  Switch,
} from '@/design/primitives';
import { ExtensionConfigDialog } from '@/features/extensions/components/ExtensionConfigDialog';
import { ExtensionDevConsoleSheet } from '@/features/extensions/components/ExtensionDevConsoleSheet';
import { matchesInterfacePrefix } from '@/features/extensions/instances';
import {
  isLocalHomieWorkspaceExtension,
  resolveExtensionDescription,
  resolveExtensionName,
  resolveSlotForExtension,
} from '@/features/extensions/views/registry';

function extensionDotTone(health: ExtensionHealth): 'ok' | 'warn' | 'err' | 'idle' {
  switch (health) {
    case 'running':
      return 'ok';
    case 'needs_config':
    case 'needs_dependencies':
      return 'warn';
    case 'failed':
      return 'err';
    case 'stopped':
      return 'idle';
  }
}

function extensionActionHint(health: ExtensionHealth): { label: string; className: string } | null {
  switch (health) {
    case 'needs_config':
      return { label: '待配置', className: 'text-warn' };
    case 'needs_dependencies':
      return { label: '缺依赖', className: 'text-warn' };
    case 'failed':
      return { label: '异常', className: 'text-err' };
    case 'running':
    case 'stopped':
      return null;
  }
}

function localWorkspaceDotTone(status: LocalWorkspaceStatus): 'ok' | 'warn' | 'err' | 'idle' {
  switch (status) {
    case 'running':
      return 'ok';
    case 'starting':
      return 'warn';
    case 'error':
      return 'err';
    case 'disabled':
      return 'idle';
  }
}

export default function ExtensionsHubView() {
  const extensionSnapshot = useHomieStore((s) => s.extensions);
  const workspace = useHomieStore((s) => s.workspace);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const refreshExtensions = useHomieStore((s) => s.refreshExtensions);
  const toggleExtension = useHomieStore((s) => s.toggleExtension);
  const reloadExtension = useHomieStore((s) => s.reloadExtension);
  const removeExtension = useHomieStore((s) => s.removeExtension);
  const configureWorkspace = useHomieStore((s) => s.configureWorkspace);

  const [hubTab, setHubTab] = useState<'installed' | 'discover'>('installed');
  const [query, setQuery] = useState('');
  const [refreshing, setRefreshing] = useState(false);

  const [configTarget, setConfigTarget] = useState<ExtensionItem | null>(null);
  const [devTarget, setDevTarget] = useState<{
    ext: ExtensionItem;
    services: ControlServiceItem[];
  } | null>(null);
  const [removeTarget, setRemoveTarget] = useState<ExtensionItem | null>(null);
  const [removingBusy, setRemovingBusy] = useState(false);
  const [openMenuId, setOpenMenuId] = useState<string | null>(null);

  // Exclude Homie's own local workspace sidecar from the cloud grid so it never duplicates the
  // top Local Workspace banner card.
  const visibleInstalled = useMemo(
    () =>
      extensionSnapshot.extensions.filter(
        (ext) => !isLocalHomieWorkspaceExtension(ext, workspace.extensionId),
      ),
    [extensionSnapshot.extensions, workspace.extensionId],
  );

  const filteredExtensions = useMemo(() => {
    const q = query.trim().toLowerCase();
    return visibleInstalled.filter((ext) => {
      if (!q) return true;
      const ownedServices = extensionSnapshot.controlServices.filter((svc) =>
        ext.controlNamespaces.includes(svc.namespace),
      );
      const displayName = resolveExtensionName(ext).toLowerCase();
      const desc = (resolveExtensionDescription(ext, ownedServices) ?? '').toLowerCase();
      return (
        displayName.includes(q) ||
        desc.includes(q) ||
        ext.id.toLowerCase().includes(q) ||
        ext.packageId.toLowerCase().includes(q)
      );
    });
  }, [extensionSnapshot.controlServices, query, visibleInstalled]);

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
      const displayName = resolveExtensionName(ext);
      toast.success(enabled ? `已启用 ${displayName}` : `已停用 ${displayName}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleReload(ext: ExtensionItem) {
    setOpenMenuId(null);
    try {
      await reloadExtension(ext.id);
      toast.success(`已重新加载 ${resolveExtensionName(ext)}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleConfirmRemove() {
    if (!removeTarget || removingBusy) return;
    const target = removeTarget;
    setRemovingBusy(true);
    try {
      await removeExtension(target.id);
      setRemoveTarget(null);
      toast.success(`已卸载 ${resolveExtensionName(target)}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setRemovingBusy(false);
    }
  }

  const wsDotTone = localWorkspaceDotTone(workspace.status);
  const wsPulsing = workspace.status === 'running' || workspace.status === 'starting';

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
                    {visibleInstalled.length}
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
            {hubTab === 'installed' ? (
              <div className="relative w-52">
                <SearchIcon className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
                <Input
                  value={query}
                  onChange={(ev) => setQuery(ev.target.value)}
                  placeholder="搜索已安装扩展…"
                  className="h-8 rounded-pill pl-8 text-xs"
                />
              </div>
            ) : null}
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
            {/* Local Homie Workspace Banner Card (truthful runtime status) */}
            <div className="homie-row-luminous space-y-2.5 rounded-lg px-4 py-3.5">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="flex min-w-0 items-center gap-3">
                  <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-md bg-accent-wash text-accent">
                    <FolderIcon className="h-4.5 w-4.5" />
                  </span>
                  <div className="min-w-0">
                    <div className="flex items-center gap-2">
                      <p className="text-sm font-medium text-primary">本机工作区</p>
                      <StatusDot tone={wsDotTone} pulse={wsPulsing} />
                      {workspace.status === 'error' ? (
                        <span className="text-2xs font-medium text-err">连接异常</span>
                      ) : null}
                    </div>
                    <p className="mt-0.5 truncate font-mono text-2xs text-muted">
                      {workspace.rootDir ?? '让云端 Homie 安全读写本机指定目录'}
                    </p>
                  </div>
                </div>

                <div className="flex shrink-0 items-center gap-2">
                  {workspace.status === 'error' ? (
                    <Button
                      size="sm"
                      variant="soft"
                      onClick={() =>
                        void configureWorkspace({
                          enabled: true,
                          rootDir: workspace.rootDir,
                        }).catch((err) => toast.error(formatBridgeError(err)))
                      }
                    >
                      <RefreshIcon className="h-3.5 w-3.5" />
                      <span>重试</span>
                    </Button>
                  ) : null}
                  <Button size="sm" variant="soft" onClick={() => setActiveTab('ext:workspace')}>
                    <span>管理</span>
                    <ArrowRightIcon className="h-3 w-3" />
                  </Button>
                  <Switch
                    label="启用本机工作区"
                    checked={workspace.enabled}
                    onCheckedChange={(enabled) =>
                      void configureWorkspace({ enabled, rootDir: workspace.rootDir }).catch(
                        (err) => toast.error(formatBridgeError(err)),
                      )
                    }
                  />
                </div>
              </div>

              {workspace.status === 'error' && workspace.lastError ? (
                <p className="truncate rounded-sm bg-err-wash px-3 py-1.5 font-mono text-2xs text-err">
                  {formatBridgeError(workspace.lastError, '工作区无法启动，请检查目录和访问权限。')}
                </p>
              ) : null}
            </div>

            {/* Cloud Mounted Extensions Grid (zero raw package/contract debugger clutter) */}
            {filteredExtensions.length === 0 ? (
              <EmptyState
                icon={<CapabilitiesIcon className="h-7 w-7" />}
                label={query.trim() ? '没有匹配的已安装扩展' : '云端暂未安装扩展'}
                className="py-12"
              />
            ) : (
              <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
                {filteredExtensions.map((ext) => {
                  const slot = resolveSlotForExtension(ext, extensionSnapshot.controlServices);
                  const Icon = slot?.icon ?? CapabilitiesIcon;
                  const displayName = resolveExtensionName(ext);
                  const ownedServices = extensionSnapshot.controlServices.filter((svc) =>
                    ext.controlNamespaces.includes(svc.namespace),
                  );
                  const service =
                    slot && !slot.aggregateServices
                      ? ownedServices.find((item) =>
                          matchesInterfacePrefix(item.interface, slot.matchInterface),
                        )
                      : null;
                  const description = resolveExtensionDescription(ext, ownedServices);
                  const isSupervised = ext.management === 'supervised';
                  const dotTone = extensionDotTone(ext.health);
                  const hint = extensionActionHint(ext.health);

                  return (
                    <div
                      key={ext.id}
                      className="homie-row-luminous flex flex-col justify-between gap-3.5 rounded-lg p-4 transition-colors hover:bg-wash"
                    >
                      <div className="space-y-2.5">
                        <div className="flex items-start justify-between gap-3">
                          <div className="flex min-w-0 items-center gap-3">
                            <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-md bg-wash text-secondary">
                              <Icon className="h-4.5 w-4.5" />
                            </span>
                            <div className="min-w-0">
                              <div className="flex items-center gap-2">
                                <h3
                                  title={displayName}
                                  className="truncate text-sm font-medium text-primary"
                                >
                                  {displayName}
                                </h3>
                                <StatusDot tone={dotTone} />
                                {hint ? (
                                  <span
                                    className={cn('shrink-0 text-2xs font-medium', hint.className)}
                                  >
                                    {hint.label}
                                  </span>
                                ) : null}
                              </div>
                            </div>
                          </div>

                          {isSupervised ? (
                            <Switch
                              label={`启用 ${displayName}`}
                              checked={ext.enabled}
                              onCheckedChange={(checked) => void handleToggle(ext, checked)}
                            />
                          ) : null}
                        </div>

                        {description ? (
                          <p
                            title={description}
                            className="line-clamp-2 text-xs leading-relaxed text-secondary"
                          >
                            {description}
                          </p>
                        ) : null}
                      </div>

                      <div className="flex items-center justify-between gap-2 border-t border-hairline pt-2.5">
                        <div className="flex items-center gap-1.5">
                          {slot && (slot.aggregateServices || service) ? (
                            <Button
                              size="sm"
                              variant="soft"
                              onClick={() => setActiveTab(`ext:${slot.slotId}`, service?.namespace)}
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
                        </div>

                        <Popover
                          open={openMenuId === ext.id}
                          onOpenChange={(open) => setOpenMenuId(open ? ext.id : null)}
                          align="end"
                          className="w-36 space-y-0.5 p-1"
                          trigger={
                            <IconButton label="更多操作" tooltipSide="top" className="h-7 w-7">
                              <MoreIcon className="h-4 w-4" />
                            </IconButton>
                          }
                        >
                          {isSupervised ? (
                            <MenuItem
                              icon={<RefreshIcon className="h-3.5 w-3.5" />}
                              onClick={() => void handleReload(ext)}
                            >
                              重新加载
                            </MenuItem>
                          ) : null}
                          <MenuItem
                            icon={<RpcIcon className="h-3.5 w-3.5" />}
                            onClick={() => {
                              setOpenMenuId(null);
                              setDevTarget({ ext, services: ownedServices });
                            }}
                          >
                            详情与调试
                          </MenuItem>
                          {isSupervised ? (
                            <MenuItem
                              tone="danger"
                              icon={<TrashIcon className="h-3.5 w-3.5" />}
                              onClick={() => {
                                setOpenMenuId(null);
                                setRemoveTarget(ext);
                              }}
                            >
                              卸载扩展
                            </MenuItem>
                          ) : null}
                        </Popover>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        ) : (
          /* Honest empty state until remote oms exposes a live ExtensionRegistryIndex catalog */
          <div className="homie-row-luminous rounded-lg">
            <EmptyState
              icon={<DiscoverIcon className="h-7 w-7" />}
              label="暂未配置扩展源索引"
              className="py-16"
            />
          </div>
        )}

        {/* Universal Schema-Driven Extension Configuration Modal */}
        <ExtensionConfigDialog
          open={configTarget !== null}
          onOpenChange={(open) => {
            if (!open) setConfigTarget(null);
          }}
          extension={configTarget}
          onSaved={() => {
            void refreshExtensions();
          }}
        />

        {/* Opt-in Extension Detail & Developer Diagnostics Sheet */}
        <ExtensionDevConsoleSheet
          open={devTarget !== null}
          onOpenChange={(open) => {
            if (!open) setDevTarget(null);
          }}
          extension={devTarget?.ext ?? null}
          services={devTarget?.services ?? []}
        />

        {/* Destructive Uninstall Confirmation Modal */}
        <ConfirmDialog
          open={removeTarget !== null}
          onOpenChange={(open) => {
            if (!open) setRemoveTarget(null);
          }}
          title="卸载扩展"
          confirmLabel="确认卸载"
          busyLabel="卸载中…"
          busy={removingBusy}
          onConfirm={handleConfirmRemove}
        >
          {removeTarget ? (
            <p className="text-xs leading-relaxed text-secondary">
              确定卸载{' '}
              <span className="font-medium text-primary">{resolveExtensionName(removeTarget)}</span>
              ？将从云端 O-Machine 停止并移除该扩展。
            </p>
          ) : null}
        </ConfirmDialog>
      </div>
    </ScrollArea>
  );
}
