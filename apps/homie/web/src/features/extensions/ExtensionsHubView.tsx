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
  Dialog,
  EmptyState,
  IconButton,
  Input,
  Popover,
  ScrollArea,
  SegmentedTabs,
  Switch,
} from '@/design/primitives';
import { ExtensionConfigForm } from '@/features/extensions/components/ExtensionConfigForm';
import { ExtensionDevConsoleDialog } from '@/features/extensions/components/ExtensionDevConsoleDialog';
import {
  isLocalHomieWorkspaceExtension,
  resolveExtensionDescription,
  resolveExtensionName,
  resolveSlotForExtension,
} from '@/features/extensions/views/registry';

function extensionDotClass(health: ExtensionHealth): string {
  switch (health) {
    case 'running':
      return 'bg-ok';
    case 'needs_config':
    case 'needs_dependencies':
      return 'bg-warn';
    case 'failed':
      return 'bg-err';
    case 'stopped':
      return 'bg-wash-hover';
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

function localWorkspaceDotClass(status: LocalWorkspaceStatus): string {
  switch (status) {
    case 'running':
      return 'bg-ok';
    case 'starting':
      return 'bg-warn';
    case 'error':
      return 'bg-err';
    case 'disabled':
      return 'bg-wash-hover';
  }
}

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
      extensions.extensions.filter(
        (ext) => !isLocalHomieWorkspaceExtension(ext, workspace.extensionId),
      ),
    [extensions.extensions, workspace.extensionId],
  );

  const filteredExtensions = useMemo(() => {
    const q = query.trim().toLowerCase();
    return visibleInstalled.filter((ext) => {
      if (!q) return true;
      const ownedServices = extensions.controlServices.filter((svc) =>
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
  }, [extensions.controlServices, query, visibleInstalled]);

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

  const wsDotClass = localWorkspaceDotClass(workspace.status);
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
                      <span className="relative flex h-2 w-2 shrink-0">
                        {wsPulsing ? (
                          <span
                            className={cn(
                              'homie-pulse-ring absolute inline-flex h-full w-full rounded-pill',
                              wsDotClass,
                            )}
                          />
                        ) : null}
                        <span
                          className={cn('relative inline-flex h-2 w-2 rounded-pill', wsDotClass)}
                        />
                      </span>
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
                  {workspace.lastError}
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
                  const slot = resolveSlotForExtension(ext, extensions.controlServices);
                  const Icon = slot?.icon ?? CapabilitiesIcon;
                  const displayName = resolveExtensionName(ext);
                  const ownedServices = extensions.controlServices.filter((svc) =>
                    ext.controlNamespaces.includes(svc.namespace),
                  );
                  const description = resolveExtensionDescription(ext, ownedServices);
                  const isSupervised = ext.management === 'supervised';
                  const dotClass = extensionDotClass(ext.health);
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
                                <span className={cn('h-2 w-2 shrink-0 rounded-pill', dotClass)} />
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
                            <span>详情与调试</span>
                          </button>
                          {isSupervised ? (
                            <button
                              type="button"
                              onClick={() => {
                                setOpenMenuId(null);
                                setRemoveTarget(ext);
                              }}
                              className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-err hover:bg-err-wash"
                            >
                              <TrashIcon className="h-3.5 w-3.5" />
                              <span>卸载扩展</span>
                            </button>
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
        <Dialog
          open={configTarget !== null}
          onOpenChange={(open) => {
            if (!open) setConfigTarget(null);
          }}
          title={configTarget ? `扩展配置 · ${resolveExtensionName(configTarget)}` : '扩展配置'}
          description={configTarget ? '保存后立即热更新至云端主机' : undefined}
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

        {/* Opt-in Extension Detail & Developer Diagnostics Sheet */}
        <ExtensionDevConsoleDialog
          open={devTarget !== null}
          onOpenChange={(open) => {
            if (!open) setDevTarget(null);
          }}
          extension={devTarget?.ext ?? null}
          services={devTarget?.services ?? []}
        />

        {/* Destructive Uninstall Confirmation Modal */}
        <Dialog
          open={removeTarget !== null}
          onOpenChange={(open) => {
            if (!open && !removingBusy) setRemoveTarget(null);
          }}
          title="卸载扩展"
          className="w-[min(380px,calc(100%-32px))]"
          footer={
            <>
              <Button
                variant="ghost"
                size="sm"
                disabled={removingBusy}
                onClick={() => setRemoveTarget(null)}
              >
                取消
              </Button>
              <Button
                variant="danger"
                size="sm"
                disabled={removingBusy}
                onClick={() => void handleConfirmRemove()}
              >
                确认卸载
              </Button>
            </>
          }
        >
          {removeTarget ? (
            <p className="text-xs leading-relaxed text-secondary">
              确定卸载{' '}
              <span className="font-medium text-primary">{resolveExtensionName(removeTarget)}</span>
              ？将从云端 O-Machine 停止并移除该扩展。
            </p>
          ) : null}
        </Dialog>
      </div>
    </ScrollArea>
  );
}
