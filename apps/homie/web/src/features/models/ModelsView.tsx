import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, HOMIE_EVENTS, homieBridge } from '@/bridge/client';
import type { OracleProviderItem, OracleRouteItem, OracleSnapshot } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { ModelsIcon, MoreIcon, PlusIcon, RefreshIcon, TrashIcon, UrgentIcon } from '@/design/icons';
import {
  Button,
  ConfirmDialog,
  EmptyState,
  IconButton,
  MenuItem,
  Popover,
  ScrollArea,
  SectionGroup,
  Select,
  Skeleton,
  StatusDot,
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

interface OracleConfirmTarget {
  action: 'delete' | 'reset';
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

  const [confirmTarget, setConfirmTarget] = useState<OracleConfirmTarget | null>(null);
  const [confirmBusy, setConfirmBusy] = useState(false);
  const [openMenuKey, setOpenMenuKey] = useState<string | null>(null);
  const reqIdRef = useRef(0);

  const loadSnapshot = useCallback(async () => {
    const reqId = ++reqIdRef.current;
    if (connection !== 'connected' || !activeMachine) {
      setSnapshot(null);
      setLoading(false);
      return;
    }
    setLoading(true);
    try {
      const data = await homieBridge.getOracleSnapshot();
      if (reqId !== reqIdRef.current) return;
      setSnapshot(data);
    } catch (err) {
      if (reqId === reqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === reqIdRef.current) {
        setLoading(false);
      }
    }
  }, [activeMachine, connection]);

  useEffect(() => {
    void loadSnapshot();
    return () => {
      reqIdRef.current += 1;
    };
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
    const modelPatch = (target: SlotRole) =>
      role === target
        ? next
          ? ({ action: 'set', value: next } as const)
          : ({ action: 'clear' } as const)
        : ({ action: 'unchanged' } as const);

    // If switching a slot onto a model that explicitly does not support reasoning while a
    // non-`off` reasoning effort is stored on that slot, clear the effort atomically so `oms`
    // accepts the config patch cleanly.
    let shouldClearEffort = false;
    if (snapshot) {
      const nextDefaults = {
        ...snapshot.defaults,
        defaultModel: role === 'default' && next ? next : snapshot.defaults.defaultModel,
        botModel: role === 'bot' ? next : snapshot.defaults.botModel,
        utilityModel: role === 'utility' ? next : snapshot.defaults.utilityModel,
        arbiterModel: role === 'arbiter' ? next : snapshot.defaults.arbiterModel,
      };
      const projected = computeOracleUsage({ ...snapshot, defaults: nextDefaults });
      const currentEffort =
        role === 'default'
          ? snapshot.defaults.defaultReasoningEffort
          : role === 'bot'
            ? snapshot.defaults.botReasoningEffort
            : role === 'utility'
              ? snapshot.defaults.utilityReasoningEffort
              : snapshot.defaults.arbiterReasoningEffort;
      if (
        projected.slots[role].supportsReasoning === false &&
        currentEffort !== null &&
        currentEffort !== 'off'
      ) {
        shouldClearEffort = true;
      }
    }
    const effortPatch = (target: SlotRole) =>
      role === target && shouldClearEffort
        ? ({ action: 'clear' } as const)
        : ({ action: 'unchanged' } as const);

    try {
      const updated = await homieBridge.patchOracleDefaults({
        defaultModel: role === 'default' && next ? next : null,
        defaultReasoningEffort: effortPatch('default'),
        botModel: modelPatch('bot'),
        botReasoningEffort: effortPatch('bot'),
        utilityModel: modelPatch('utility'),
        utilityReasoningEffort: effortPatch('utility'),
        arbiterModel: modelPatch('arbiter'),
        arbiterReasoningEffort: effortPatch('arbiter'),
      });
      setSnapshot(updated);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setPatchingSlot(null);
    }
  }

  async function handleSelectEffort(role: SlotRole, value: EffortSelectValue) {
    setPatchingSlot(role);
    const patch =
      value === 'auto' ? ({ action: 'clear' } as const) : ({ action: 'set', value } as const);
    const effortPatch = (target: SlotRole) =>
      role === target ? patch : ({ action: 'unchanged' } as const);
    try {
      const updated = await homieBridge.patchOracleDefaults({
        defaultModel: null,
        defaultReasoningEffort: effortPatch('default'),
        botModel: { action: 'unchanged' },
        botReasoningEffort: effortPatch('bot'),
        utilityModel: { action: 'unchanged' },
        utilityReasoningEffort: effortPatch('utility'),
        arbiterModel: { action: 'unchanged' },
        arbiterReasoningEffort: effortPatch('arbiter'),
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

  async function handleConfirmTarget() {
    if (!confirmTarget) return;
    setConfirmBusy(true);
    try {
      let updated: OracleSnapshot;
      if (confirmTarget.action === 'delete') {
        updated =
          confirmTarget.kind === 'provider'
            ? await homieBridge.deleteOracleProvider(confirmTarget.id)
            : await homieBridge.deleteOracleRoute(confirmTarget.id);
        toast.success(`已删除 ${confirmTarget.id}`);
      } else {
        updated =
          confirmTarget.kind === 'provider'
            ? await homieBridge.resetOracleProvider(confirmTarget.id)
            : await homieBridge.resetOracleRoute(confirmTarget.id);
        toast.success(`已恢复 ${confirmTarget.id}`);
      }
      setSnapshot(updated);
      setConfirmTarget(null);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setConfirmBusy(false);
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
        label="连接主机后管理模型"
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
              <Skeleton className="h-9" />
            </div>
          ) : defaults && usage ? (
            (['default', 'bot', 'utility', 'arbiter'] as const).map((role) => {
              const slot = usage.slots[role];
              const explicitValue =
                role === 'default'
                  ? defaults.defaultModel || null
                  : role === 'bot'
                    ? defaults.botModel
                    : role === 'utility'
                      ? defaults.utilityModel
                      : defaults.arbiterModel;
              const showEffort = slot.supportsReasoning !== false;
              const effortValue: EffortSelectValue =
                role === 'default'
                  ? (defaults.defaultReasoningEffort ?? 'auto')
                  : role === 'bot'
                    ? (defaults.botReasoningEffort ?? 'auto')
                    : role === 'utility'
                      ? (defaults.utilityReasoningEffort ?? 'auto')
                      : (defaults.arbiterReasoningEffort ?? 'auto');
              const inheritLabel =
                role === 'arbiter' && defaults.utilityModel?.trim() ? '同辅助' : '同主脑';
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
                        label={`${SLOT_LABELS[role]}推理强度`}
                        align="end"
                        className="w-[78px] shrink-0 px-2.5"
                      />
                    ) : null}

                    <ModelPicker
                      value={explicitValue}
                      tone={slot.tone}
                      tooltip={slot.tooltip}
                      allowInherit={role !== 'default'}
                      inheritLabel={inheritLabel}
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
                          <MenuItem
                            icon={<RefreshIcon className="h-3.5 w-3.5" />}
                            onClick={() => {
                              setOpenMenuKey(null);
                              setConfirmTarget({
                                action: 'reset',
                                kind: 'provider',
                                id: item.id,
                                impactedSlots: state.usedBy,
                              });
                            }}
                          >
                            恢复默认
                          </MenuItem>
                        ) : null}
                        <MenuItem
                          tone="danger"
                          icon={<TrashIcon className="h-3.5 w-3.5" />}
                          onClick={() => {
                            setOpenMenuKey(null);
                            setConfirmTarget({
                              action: 'delete',
                              kind: 'provider',
                              id: item.id,
                              impactedSlots: state.usedBy,
                            });
                          }}
                        >
                          删除
                        </MenuItem>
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
              <span>添加</span>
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
                          <MenuItem
                            icon={<RefreshIcon className="h-3.5 w-3.5" />}
                            onClick={() => {
                              setOpenMenuKey(null);
                              setConfirmTarget({
                                action: 'reset',
                                kind: 'route',
                                id: route.alias,
                                impactedSlots: state.usedBy,
                              });
                            }}
                          >
                            恢复默认
                          </MenuItem>
                        ) : null}
                        <MenuItem
                          tone="danger"
                          icon={<TrashIcon className="h-3.5 w-3.5" />}
                          onClick={() => {
                            setOpenMenuKey(null);
                            setConfirmTarget({
                              action: 'delete',
                              kind: 'route',
                              id: route.alias,
                              impactedSlots: state.usedBy,
                            });
                          }}
                        >
                          删除
                        </MenuItem>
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

      <ConfirmDialog
        open={confirmTarget !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmTarget(null);
        }}
        title={
          confirmTarget?.action === 'reset'
            ? confirmTarget.kind === 'provider'
              ? '恢复默认供应商'
              : '恢复默认路由'
            : confirmTarget?.kind === 'provider'
              ? '删除供应商'
              : '删除容灾路由'
        }
        confirmLabel={confirmTarget?.action === 'reset' ? '确认恢复' : '确认删除'}
        busyLabel={confirmTarget?.action === 'reset' ? '恢复中…' : '删除中…'}
        busy={confirmBusy}
        onConfirm={handleConfirmTarget}
      >
        {confirmTarget ? (
          <div className="space-y-2 text-xs text-secondary">
            <p>
              {confirmTarget.action === 'reset' ? '确定清除 ' : '确定删除 '}
              <span className="font-mono font-medium text-primary">{confirmTarget.id}</span>
              {confirmTarget.action === 'reset' ? ' 的自定义覆盖并恢复为默认配置？' : '？'}
            </p>
            {confirmTarget.action === 'delete' && confirmTarget.impactedSlots.length > 0 ? (
              <p className="text-err">
                当前正被 {formatSlotNames(confirmTarget.impactedSlots)} 使用，删除后需重新选择模型。
              </p>
            ) : null}
          </div>
        ) : null}
      </ConfirmDialog>
    </ScrollArea>
  );
}
