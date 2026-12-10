import { useCallback, useEffect, useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, HOMIE_EVENTS, homieBridge } from '@/bridge/client';
import type { OracleProviderItem, OracleRouteItem, OracleSnapshot } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { ModelsIcon, MoreIcon, PlusIcon, RefreshIcon, TrashIcon, UrgentIcon } from '@/design/icons';
import {
  Button,
  Dialog,
  EmptyState,
  IconButton,
  Popover,
  ScrollArea,
  SectionGroup,
  Select,
  Skeleton,
} from '@/design/primitives';
import { ModelPicker } from '@/features/models/ModelPicker';
import {
  computeOracleUsage,
  type EffortSelectValue,
  formatProviderHost,
  formatSlotNames,
  REASONING_EFFORT_OPTIONS,
  SLOT_LABELS,
  type SlotRole,
} from '@/features/models/modelState';
import { ProviderEditorDialog } from '@/features/models/ProviderEditorDialog';
import { RouteEditorDialog } from '@/features/models/RouteEditorDialog';
import { StatusDot } from '@/features/models/StatusDot';

interface DeleteTarget {
  kind: 'provider' | 'route';
  id: string;
  impactedSlots: SlotRole[];
}

export default function ModelsView() {
  const connection = useHomieStore((s) => s.machine.connection);
  const activeMachine = useHomieStore((s) => s.machine.activeMachine);
  const [snapshot, setSnapshot] = useState<OracleSnapshot | null>(null);
  const [loading, setLoading] = useState(false);
  const [patchingSlot, setPatchingSlot] = useState<SlotRole | null>(null);
  const [probingTarget, setProbingTarget] = useState<string | null>(null);

  const [providerDialogOpen, setProviderDialogOpen] = useState(false);
  const [editingProvider, setEditingProvider] = useState<OracleProviderItem | null>(null);

  const [routeDialogOpen, setRouteDialogOpen] = useState(false);
  const [editingRoute, setEditingRoute] = useState<OracleRouteItem | null>(null);

  const [deleteTarget, setDeleteTarget] = useState<DeleteTarget | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [openMenuKey, setOpenMenuKey] = useState<string | null>(null);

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

  useEffect(() => {
    if (connection !== 'connected') return;
    let active = true;
    let unlisten: (() => void) | null = null;
    void homieBridge
      .onEvent<OracleSnapshot>(HOMIE_EVENTS.ORACLE_CHANGED, (next) => {
        if (active) setSnapshot(next);
      })
      .then((fn) => {
        if (active) {
          unlisten = fn;
        } else {
          fn();
        }
      });
    return () => {
      active = false;
      unlisten?.();
    };
  }, [connection]);

  const usage = useMemo(() => (snapshot ? computeOracleUsage(snapshot) : null), [snapshot]);

  async function handleSelectSlotModel(role: SlotRole, next: string | null) {
    setPatchingSlot(role);
    try {
      const updated = await homieBridge.patchOracleDefaults({
        defaultModel: role === 'default' && next ? next : null,
        defaultReasoningEffort: { action: 'unchanged' },
        botModel:
          role === 'bot'
            ? next
              ? { action: 'set', value: next }
              : { action: 'clear' }
            : { action: 'unchanged' },
        botReasoningEffort: { action: 'unchanged' },
        utilityModel:
          role === 'utility'
            ? next
              ? { action: 'set', value: next }
              : { action: 'clear' }
            : { action: 'unchanged' },
      });
      setSnapshot(updated);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setPatchingSlot(null);
    }
  }

  async function handleSelectEffort(role: 'default' | 'bot', value: EffortSelectValue) {
    setPatchingSlot(role);
    const patch =
      value === 'auto' ? ({ action: 'clear' } as const) : ({ action: 'set', value } as const);
    try {
      const updated = await homieBridge.patchOracleDefaults({
        defaultModel: null,
        defaultReasoningEffort: role === 'default' ? patch : { action: 'unchanged' },
        botModel: { action: 'unchanged' },
        botReasoningEffort: role === 'bot' ? patch : { action: 'unchanged' },
        utilityModel: { action: 'unchanged' },
      });
      setSnapshot(updated);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setPatchingSlot(null);
    }
  }

  async function handleProbe(target: string, key: string) {
    if (!target.trim()) return;
    setProbingTarget(key);
    try {
      const report = await homieBridge.probeOracle({
        model: target,
        draftProtocol: null,
        draftBaseUrl: null,
        draftApiKey: null,
        reuseSecretsFromProvider: null,
      });
      toast.success(`${report.provider}/${report.model} · ${report.ttftMs ?? report.latencyMs}ms`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setProbingTarget(null);
    }
  }

  async function handleResetProvider(id: string) {
    setOpenMenuKey(null);
    try {
      const updated = await homieBridge.resetOracleProvider(id);
      setSnapshot(updated);
      toast.success(`已恢复 ${id}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleResetRoute(alias: string) {
    setOpenMenuKey(null);
    try {
      const updated = await homieBridge.resetOracleRoute(alias);
      setSnapshot(updated);
      toast.success(`已恢复 ${alias}`);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleConfirmDelete() {
    if (!deleteTarget) return;
    setDeleting(true);
    try {
      const updated =
        deleteTarget.kind === 'provider'
          ? await homieBridge.deleteOracleProvider(deleteTarget.id)
          : await homieBridge.deleteOracleRoute(deleteTarget.id);
      setSnapshot(updated);
      toast.success(`已删除 ${deleteTarget.id}`);
      setDeleteTarget(null);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setDeleting(false);
    }
  }

  function openAddProvider() {
    setEditingProvider(null);
    setProviderDialogOpen(true);
  }

  if (connection !== 'connected') {
    return (
      <EmptyState
        icon={<ModelsIcon className="h-8 w-8" />}
        label="连接服务器后管理模型"
        className="h-full"
      />
    );
  }

  const defaults = snapshot?.defaults;
  const providers = snapshot?.providers ?? [];
  const routes = snapshot?.routes ?? [];
  const models = snapshot?.models ?? [];

  const shouldOfferSetDefault = usage?.slots.default.tone !== 'ok';

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className="mx-auto max-w-4xl space-y-6 pb-4">
        {/* Tier 1: Default Kernel Model Slots */}
        <SectionGroup title="默认模型">
          {loading && !snapshot ? (
            <div className="space-y-2 p-4">
              <Skeleton className="h-9" />
              <Skeleton className="h-9" />
              <Skeleton className="h-9" />
            </div>
          ) : defaults && usage ? (
            (['default', 'bot', 'utility'] as const).map((role) => {
              const slot = usage.slots[role];
              const explicitValue =
                role === 'default'
                  ? defaults.defaultModel || null
                  : role === 'bot'
                    ? defaults.botModel
                    : defaults.utilityModel;
              const showEffort =
                (role === 'default' || role === 'bot') && slot.supportsReasoning !== false;
              const effortValue: EffortSelectValue =
                role === 'default'
                  ? (defaults.defaultReasoningEffort ?? 'auto')
                  : (defaults.botReasoningEffort ?? 'auto');
              const canProbe = Boolean(explicitValue) && slot.tone !== 'err';
              const probeKey = `slot:${role}`;

              return (
                <div
                  key={role}
                  className="flex items-center justify-between gap-3 px-4 py-2.5 transition-colors hover:bg-wash"
                >
                  <span className="shrink-0 text-sm font-medium text-primary">
                    {SLOT_LABELS[role]}
                  </span>

                  <div className="flex min-w-0 items-center gap-1.5">
                    {showEffort ? (
                      <Select
                        value={effortValue}
                        disabled={patchingSlot !== null}
                        onValueChange={(next) => void handleSelectEffort(role, next)}
                        options={REASONING_EFFORT_OPTIONS}
                        ariaLabel={`${SLOT_LABELS[role]}推理强度`}
                        className="min-w-[74px] px-2.5"
                      />
                    ) : null}

                    <ModelPicker
                      value={explicitValue}
                      tone={slot.tone}
                      tooltip={slot.tooltip}
                      allowInherit={role !== 'default'}
                      disabled={patchingSlot !== null}
                      providers={providers}
                      routes={routes}
                      models={models}
                      onSelect={(next) => void handleSelectSlotModel(role, next)}
                      onAddProvider={openAddProvider}
                    />

                    {canProbe ? (
                      <IconButton
                        label="测速"
                        tooltipSide="left"
                        disabled={probingTarget !== null}
                        onClick={() => void handleProbe(explicitValue ?? '', probeKey)}
                        className="h-7 w-7"
                      >
                        <UrgentIcon
                          className={cn(
                            'h-3.5 w-3.5',
                            probingTarget === probeKey && 'animate-pulse text-accent',
                          )}
                        />
                      </IconButton>
                    ) : (
                      <span className="h-7 w-7 shrink-0" aria-hidden="true" />
                    )}
                  </div>
                </div>
              );
            })
          ) : null}
        </SectionGroup>

        {/* Tier 2: Providers */}
        <SectionGroup
          title="供应商"
          action={
            <div className="flex items-center gap-1.5">
              <IconButton
                label="刷新"
                tooltipSide="bottom"
                disabled={loading}
                onClick={() => void loadSnapshot()}
                className="h-7 w-7"
              >
                <RefreshIcon className={cn('h-3.5 w-3.5', loading && 'animate-spin')} />
              </IconButton>
              <Button variant="primary" size="sm" onClick={openAddProvider}>
                <PlusIcon className="h-3.5 w-3.5" />
                <span>添加</span>
              </Button>
            </div>
          }
        >
          {loading && !snapshot ? (
            <div className="space-y-2 p-4">
              <Skeleton className="h-11" />
            </div>
          ) : providers.length === 0 ? (
            <div className="flex items-center justify-between px-4 py-3 text-xs text-muted">
              <span>暂无供应商</span>
              <Button variant="ghost" size="sm" onClick={openAddProvider}>
                <PlusIcon className="h-3 w-3" />
                <span>添加</span>
              </Button>
            </div>
          ) : (
            providers.map((item) => {
              const state = usage?.providers.get(item.id) ?? {
                tone: 'idle' as const,
                tooltip: '未分配',
                usedBy: [],
                usedByRoutes: [],
              };
              const host = formatProviderHost(item.baseUrl);
              const menuKey = `provider:${item.id}`;

              return (
                <div
                  key={item.id}
                  className="flex items-center justify-between gap-3 px-4 py-3 transition-colors hover:bg-wash"
                >
                  <div className="min-w-0 flex-1 space-y-0.5">
                    <div className="flex items-center gap-2">
                      <StatusDot tone={state.tone} tooltip={state.tooltip} />
                      <span
                        className={cn(
                          'truncate text-sm font-medium',
                          state.tone === 'idle' ? 'text-secondary' : 'text-primary',
                        )}
                      >
                        {item.id}
                      </span>
                    </div>
                    <p className="truncate pl-3.5 font-mono text-2xs text-muted">
                      {host}
                      {item.catalogModelCount > 0 ? ` · ${item.catalogModelCount} 模型` : ''}
                    </p>
                  </div>

                  <div className="flex shrink-0 items-center gap-1">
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
                    <Popover
                      open={openMenuKey === menuKey}
                      onOpenChange={(open) => setOpenMenuKey(open ? menuKey : null)}
                      align="end"
                      sideOffset={6}
                      className="w-32 p-1"
                      trigger={
                        <button
                          type="button"
                          aria-label={`${item.id} 更多操作`}
                          className="flex h-7 w-7 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                        >
                          <MoreIcon className="h-4 w-4" />
                        </button>
                      }
                    >
                      <div className="space-y-0.5">
                        {item.overridden ? (
                          <button
                            type="button"
                            onClick={() => void handleResetProvider(item.id)}
                            className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                          >
                            <RefreshIcon className="h-3.5 w-3.5" />
                            <span>恢复默认</span>
                          </button>
                        ) : null}
                        <button
                          type="button"
                          onClick={() => {
                            setOpenMenuKey(null);
                            setDeleteTarget({
                              kind: 'provider',
                              id: item.id,
                              impactedSlots: state.usedBy,
                            });
                          }}
                          className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-err transition-colors outline-none hover:bg-wash-hover"
                        >
                          <TrashIcon className="h-3.5 w-3.5" />
                          <span>删除</span>
                        </button>
                      </div>
                    </Popover>
                  </div>
                </div>
              );
            })
          )}
        </SectionGroup>

        {/* Tier 3: Failover Routes */}
        <SectionGroup
          title="容灾路由"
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
              <span>新增</span>
            </Button>
          }
        >
          {routes.length === 0 ? (
            <div className="px-4 py-3 text-xs text-muted">暂无容灾路由</div>
          ) : (
            routes.map((route) => {
              const state = usage?.routes.get(route.alias) ?? {
                tone: 'idle' as const,
                tooltip: '未分配',
                usedBy: [],
                brokenProviders: new Set<string>(),
              };
              const menuKey = `route:${route.alias}`;
              const probeKey = `route:${route.alias}`;

              return (
                <div
                  key={route.alias}
                  className="flex items-center justify-between gap-3 px-4 py-3 transition-colors hover:bg-wash"
                >
                  <div className="min-w-0 flex-1 space-y-1">
                    <div className="flex items-center gap-2">
                      <StatusDot tone={state.tone} tooltip={state.tooltip} />
                      <span
                        className={cn(
                          'truncate font-mono text-sm font-medium',
                          state.tone === 'idle' ? 'text-secondary' : 'text-primary',
                        )}
                      >
                        {route.alias}
                      </span>
                    </div>
                    <div className="flex flex-wrap items-center gap-1.5 pl-3.5 font-mono text-2xs text-muted">
                      {route.targets.map((target, idx) => {
                        const broken = state.brokenProviders.has(target.provider);
                        return (
                          <span
                            key={`${target.provider}/${target.model}`}
                            className="inline-flex items-center gap-1.5"
                          >
                            {idx > 0 ? <span className="text-muted/60">→</span> : null}
                            <span className={cn(broken && 'text-err')}>
                              {target.provider} / {target.model}
                            </span>
                          </span>
                        );
                      })}
                    </div>
                  </div>

                  <div className="flex shrink-0 items-center gap-1">
                    <IconButton
                      label="测速"
                      tooltipSide="left"
                      disabled={probingTarget !== null || !route.enabled}
                      onClick={() => void handleProbe(route.alias, probeKey)}
                      className="h-7 w-7"
                    >
                      <UrgentIcon
                        className={cn(
                          'h-3.5 w-3.5',
                          probingTarget === probeKey && 'animate-pulse text-accent',
                        )}
                      />
                    </IconButton>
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
                    <Popover
                      open={openMenuKey === menuKey}
                      onOpenChange={(open) => setOpenMenuKey(open ? menuKey : null)}
                      align="end"
                      sideOffset={6}
                      className="w-32 p-1"
                      trigger={
                        <button
                          type="button"
                          aria-label={`${route.alias} 更多操作`}
                          className="flex h-7 w-7 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                        >
                          <MoreIcon className="h-4 w-4" />
                        </button>
                      }
                    >
                      <div className="space-y-0.5">
                        {route.overridden ? (
                          <button
                            type="button"
                            onClick={() => void handleResetRoute(route.alias)}
                            className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                          >
                            <RefreshIcon className="h-3.5 w-3.5" />
                            <span>恢复默认</span>
                          </button>
                        ) : null}
                        <button
                          type="button"
                          onClick={() => {
                            setOpenMenuKey(null);
                            setDeleteTarget({
                              kind: 'route',
                              id: route.alias,
                              impactedSlots: state.usedBy,
                            });
                          }}
                          className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-err transition-colors outline-none hover:bg-wash-hover"
                        >
                          <TrashIcon className="h-3.5 w-3.5" />
                          <span>删除</span>
                        </button>
                      </div>
                    </Popover>
                  </div>
                </div>
              );
            })
          )}
        </SectionGroup>
      </div>

      <ProviderEditorDialog
        open={providerDialogOpen}
        onOpenChange={setProviderDialogOpen}
        editing={editingProvider}
        offerSetAsDefault={shouldOfferSetDefault}
        onSaved={setSnapshot}
      />

      <RouteEditorDialog
        open={routeDialogOpen}
        onOpenChange={setRouteDialogOpen}
        editing={editingRoute}
        providers={providers}
        onSaved={setSnapshot}
      />

      <Dialog
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null);
        }}
        title={deleteTarget?.kind === 'provider' ? '删除供应商' : '删除容灾路由'}
        footer={
          <>
            <Button variant="ghost" size="sm" onClick={() => setDeleteTarget(null)}>
              取消
            </Button>
            <Button
              variant="danger"
              size="sm"
              disabled={deleting}
              onClick={() => void handleConfirmDelete()}
            >
              {deleting ? '删除中…' : '确认删除'}
            </Button>
          </>
        }
      >
        <div className="space-y-2 text-xs text-secondary">
          <p>
            确定删除 <span className="font-mono font-medium text-primary">{deleteTarget?.id}</span>
            ？
          </p>
          {deleteTarget && deleteTarget.impactedSlots.length > 0 ? (
            <p className="text-err">
              当前正被 {formatSlotNames(deleteTarget.impactedSlots)} 使用，删除后需重新选择模型。
            </p>
          ) : null}
        </div>
      </Dialog>
    </ScrollArea>
  );
}
