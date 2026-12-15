import { useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  BotsIcon,
  CameraIcon,
  ConfigIcon,
  CopyIcon,
  EmbodiedIcon,
  LockIcon,
  LockOpenIcon,
  MoreIcon,
  PlusIcon,
  PulseIcon,
  StopIcon,
  TrashIcon,
  UnlinkIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  ConfirmDialog,
  EmptyState,
  FilterChips,
  IconButton,
  MenuItem,
  Popover,
  Select,
  type SelectOption,
  Skeleton,
  StatusDot,
  Switch,
} from '@/design/primitives';
import { useBotWorkspaceStore } from '@/features/bots/botWorkspaceStore';
import {
  MetricStrip,
  type MetricStripItem,
} from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type BodySummary,
  CEREBELLUM_BRAIN_ONLY,
  CEREBELLUM_FOLLOW_DEFAULT,
  type CerebellumSummary,
  canUnlockBody,
  type EmbodiedStatusReport,
  formatWsUrl,
  isBodyActive,
  type RemoveResponse,
  resolveBodyCerebellumSelectValue,
  resolveBodyDisplayName,
  resolveBodyVisualStatus,
  resolveCerebellumDisplayName,
  type SessionEmergencyStopResponse,
  TRANSPORT_LABELS,
} from '@/features/extensions/views/embodied/types';

export interface EmbodiedBodiesTabProps {
  namespace: string;
  status: EmbodiedStatusReport | null;
  bodies: BodySummary[];
  cerebellums: CerebellumSummary[];
  loading: boolean;
  onAddBody: () => void;
  onInspectBody: (bodyId: string, initialTab: 'live' | 'config', autoSense?: boolean) => void;
  onOpenTraceForBody: (bodyId: string) => void;
  onMutated: () => void;
}

type BodyFilter = 'all' | 'online' | 'active' | 'disabled';

interface BodyConfirmTarget {
  kind: 'unlock' | 'detach' | 'remove';
  bodyId: string;
  title: string;
}

export function EmbodiedBodiesTab({
  namespace,
  status,
  bodies,
  cerebellums,
  loading,
  onAddBody,
  onInspectBody,
  onOpenTraceForBody,
  onMutated,
}: EmbodiedBodiesTabProps) {
  const bots = useHomieStore((s) => s.bots.bots);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const selectBot = useBotWorkspaceStore((s) => s.selectBot);

  const botNames = useMemo(() => new Map(bots.map((b) => [b.id, b.name || b.id])), [bots]);

  const [filter, setFilter] = useState<BodyFilter>('all');
  const [busyBodyId, setBusyBodyId] = useState<string | null>(null);
  const [openMenuId, setOpenMenuId] = useState<string | null>(null);
  const [confirmTarget, setConfirmTarget] = useState<BodyConfirmTarget | null>(null);
  const [confirmBusy, setConfirmBusy] = useState(false);

  const counts = useMemo(() => {
    let online = 0;
    let active = 0;
    let disabled = 0;
    for (const b of bodies) {
      if (b.online) online += 1;
      if (isBodyActive(b)) active += 1;
      if (!b.spec.enabled) disabled += 1;
    }
    return { all: bodies.length, online, active, disabled };
  }, [bodies]);

  const visibleBodies = useMemo(() => {
    if (filter === 'all') return bodies;
    if (filter === 'online') return bodies.filter((b) => b.online);
    if (filter === 'active') return bodies.filter(isBodyActive);
    return bodies.filter((b) => !b.spec.enabled);
  }, [bodies, filter]);

  const cerebellumById = useMemo(
    () => new Map(cerebellums.map((c) => [c.spec.id, c])),
    [cerebellums],
  );

  const cerebellumOptions = useMemo<SelectOption[]>(() => {
    const modeDefaults = status?.mode_defaults ?? {};
    const defaultDiscreteId = modeDefaults.discrete_choice;
    const defaultDiscreteName = defaultDiscreteId
      ? (() => {
          const found = cerebellumById.get(defaultDiscreteId);
          return found ? resolveCerebellumDisplayName(found) : defaultDiscreteId;
        })()
      : null;
    const defaultHint = defaultDiscreteName ? `默认 · ${defaultDiscreteName}` : '跟随默认';
    const items: SelectOption[] = [
      { value: CEREBELLUM_FOLLOW_DEFAULT, label: defaultHint },
      ...cerebellums.map((c) => ({
        value: c.spec.id,
        label: resolveCerebellumDisplayName(c),
        description: c.circuit_open ? '已熔断 · 请前往小脑页签恢复' : (c.spec.model ?? undefined),
      })),
      { value: CEREBELLUM_BRAIN_ONLY, label: '仅大脑模式' },
    ];
    return items;
  }, [cerebellumById, cerebellums, status?.mode_defaults]);

  const wsUrl = formatWsUrl(status?.ws_listen_addr);

  async function handleCopyWsUrl() {
    if (!wsUrl) return;
    try {
      await navigator.clipboard.writeText(wsUrl);
      toast.success('已复制 WS 接入地址');
    } catch {
      toast.error('复制失败');
    }
  }

  function handleJumpToBot(botId: string) {
    selectBot(botId);
    setActiveTab('bots');
  }

  async function handleToggleEnabled(body: BodySummary, nextEnabled: boolean) {
    if (busyBodyId) return;
    setBusyBodyId(body.spec.id);
    try {
      await callExtensionJson<BodySummary>(namespace, 'body.set_enabled', {
        body_id: body.spec.id,
        enabled: nextEnabled,
      });
      toast.success(
        nextEnabled
          ? `已启用 ${resolveBodyDisplayName(body)}`
          : `已停用 ${resolveBodyDisplayName(body)}`,
      );
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusyBodyId(null);
    }
  }

  async function handleBindCerebellum(body: BodySummary, nextValue: string) {
    if (busyBodyId) return;
    setBusyBodyId(body.spec.id);
    try {
      if (nextValue === CEREBELLUM_FOLLOW_DEFAULT) {
        await callExtensionJson<BodySummary>(namespace, 'body.patch', {
          body_id: body.spec.id,
          default_cerebellum_id: null,
          cerebellum_disabled: false,
        });
      } else if (nextValue === CEREBELLUM_BRAIN_ONLY) {
        await callExtensionJson<BodySummary>(namespace, 'body.bind_cerebellum', {
          body_id: body.spec.id,
          cerebellum_id: null,
        });
      } else {
        await callExtensionJson<BodySummary>(namespace, 'body.bind_cerebellum', {
          body_id: body.spec.id,
          cerebellum_id: nextValue,
        });
      }
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusyBodyId(null);
    }
  }

  /** Emergency kill-switch fires immediately with zero modal friction. */
  async function handleEmergencyStop(body: BodySummary) {
    if (busyBodyId) return;
    setBusyBodyId(body.spec.id);
    try {
      await callExtensionJson<SessionEmergencyStopResponse>(namespace, 'session.emergency_stop', {
        body_id: body.spec.id,
        reason: 'Homie 操作员急停',
      });
      toast.warning(`已急停 ${resolveBodyDisplayName(body)}`);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusyBodyId(null);
    }
  }

  async function handleSafetyLock(body: BodySummary) {
    if (busyBodyId) return;
    setBusyBodyId(body.spec.id);
    try {
      await callExtensionJson(namespace, 'body.lock', {
        body_id: body.spec.id,
        reason: 'Homie 操作员上锁',
      });
      toast.success(`已为 ${resolveBodyDisplayName(body)} 启用安全锁`);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusyBodyId(null);
    }
  }

  async function handleConfirmAction() {
    if (!confirmTarget) return;
    setConfirmBusy(true);
    try {
      if (confirmTarget.kind === 'unlock') {
        await callExtensionJson(namespace, 'body.unlock', {
          body_id: confirmTarget.bodyId,
          reason: 'Homie 操作员解锁',
        });
        toast.success(`已解锁 ${confirmTarget.title}`);
      } else if (confirmTarget.kind === 'detach') {
        await callExtensionJson(namespace, 'session.detach', {
          body_id: confirmTarget.bodyId,
          reason: 'Homie 操作员断开分身',
        });
        toast.success(`已断开 ${confirmTarget.title} 的分身控制`);
      } else {
        await callExtensionJson<RemoveResponse>(namespace, 'body.remove', {
          body_id: confirmTarget.bodyId,
        });
        toast.success(`已删除 ${confirmTarget.title}`);
      }
      setConfirmTarget(null);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setConfirmBusy(false);
    }
  }

  const metricItems: MetricStripItem[] = [
    { label: '在线', value: `${counts.online}/${counts.all}` },
    { label: '运行中', value: counts.active },
    { label: '小脑', value: status?.cerebellum_count ?? cerebellums.length },
  ];

  return (
    <div className="space-y-4">
      <MetricStrip
        items={metricItems}
        right={
          <div className="flex items-center gap-2">
            {status?.force_require_safety_unlock ? (
              <Badge tone="warn" className="text-2xs">
                全局安全锁
              </Badge>
            ) : null}
            {wsUrl ? (
              <button
                type="button"
                onClick={() => void handleCopyWsUrl()}
                title="点击复制反向 WS 接入地址"
                className="inline-flex cursor-pointer items-center gap-1 rounded-sm px-1.5 py-0.5 font-mono text-2xs text-muted transition-colors outline-none hover:bg-wash hover:text-primary"
              >
                <span className="max-w-[200px] truncate">{wsUrl}</span>
                <CopyIcon className="h-3 w-3 shrink-0" />
              </button>
            ) : null}
          </div>
        }
      />

      {bodies.length > 3 ? (
        <FilterChips
          size="xs"
          value={filter}
          onValueChange={setFilter}
          options={[
            { value: 'all', label: '全部', count: counts.all },
            { value: 'online', label: '在线', count: counts.online },
            { value: 'active', label: '运行中', count: counts.active },
            { value: 'disabled', label: '已停用', count: counts.disabled },
          ]}
        />
      ) : null}

      {loading ? (
        <div className="space-y-2.5">
          <Skeleton className="h-24 w-full rounded-md" />
          <Skeleton className="h-24 w-full rounded-md" />
        </div>
      ) : visibleBodies.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<EmbodiedIcon className="h-7 w-7" />}
            label={bodies.length === 0 ? '尚未添加具身身体' : '当前筛选下暂无身体'}
            action={
              bodies.length === 0 ? (
                <Button size="sm" variant="primary" onClick={onAddBody}>
                  <PlusIcon className="h-3.5 w-3.5" />
                  <span>添加身体</span>
                </Button>
              ) : undefined
            }
            className="py-14"
          />
        </div>
      ) : (
        <div className="space-y-2.5">
          {visibleBodies.map((body) => {
            const title = resolveBodyDisplayName(body);
            const visual = resolveBodyVisualStatus(body);
            const active = isBodyActive(body);
            const unlockable = canUnlockBody(body);
            const busy = busyBodyId === body.spec.id;
            const boundBotId = body.session.bound_bot_id ?? null;
            const boundBotLabel = boundBotId ? (botNames.get(boundBotId) ?? boundBotId) : null;
            const selectVal = resolveBodyCerebellumSelectValue(body.spec);
            const effectiveCerebellumId = body.spec.cerebellum_disabled
              ? null
              : (body.spec.default_cerebellum_id ??
                body.session.active_cerebellum_id ??
                status?.mode_defaults?.discrete_choice ??
                null);
            const boundCerebellumCircuitOpen = Boolean(
              effectiveCerebellumId && cerebellumById.get(effectiveCerebellumId)?.circuit_open,
            );
            const isEmergencyHold = body.session.state === 'emergency_hold';
            const isPausedByHuman = body.session.state === 'paused_by_human';

            const secondaryLine =
              (isEmergencyHold || isPausedByHuman) && body.session.hold_reason
                ? {
                    text: body.session.hold_reason,
                    tone: isEmergencyHold ? 'err' : ('warn' as const),
                  }
                : body.session.directive?.intent
                  ? { text: body.session.directive.intent, tone: 'primary' as const }
                  : body.session.last_summary_preview
                    ? { text: body.session.last_summary_preview, tone: 'secondary' as const }
                    : !body.spec.enabled
                      ? { text: '已停用 · 保留配置与凭证', tone: 'muted' as const }
                      : !body.online
                        ? { text: '等待身体连入', tone: 'muted' as const }
                        : { text: '在线待命，等待分身接管', tone: 'muted' as const };

            return (
              <article
                key={body.spec.id}
                className={cn(
                  'homie-row-luminous overflow-hidden rounded-md transition-opacity',
                  !body.spec.enabled && 'opacity-70',
                )}
              >
                {/* Row 1: identity + single primary status badge + immediate safety / power */}
                <div className="flex items-center justify-between gap-3 px-4 py-3">
                  <button
                    type="button"
                    onClick={() => onInspectBody(body.spec.id, 'live')}
                    className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 text-left outline-none"
                  >
                    <StatusDot tone={visual.dotTone} pulse={visual.pulse} tooltip={visual.label} />
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="truncate text-sm font-medium text-primary">{title}</span>
                        {title !== body.spec.id ? (
                          <span className="truncate font-mono text-2xs text-muted">
                            {body.spec.id}
                          </span>
                        ) : null}
                        <Badge tone={visual.badgeTone} className="text-2xs">
                          {visual.label}
                        </Badge>
                        <span className="text-2xs text-muted">
                          {TRANSPORT_LABELS[body.spec.transport.kind]}
                        </span>
                      </div>
                    </div>
                  </button>

                  <div className="flex shrink-0 items-center gap-2">
                    {active ? (
                      <Button
                        size="sm"
                        variant="danger"
                        disabled={busy}
                        onClick={() => void handleEmergencyStop(body)}
                      >
                        <StopIcon className="h-3.5 w-3.5" />
                        <span>急停</span>
                      </Button>
                    ) : unlockable ? (
                      <Button
                        size="sm"
                        variant="soft"
                        disabled={busy}
                        onClick={() =>
                          setConfirmTarget({
                            kind: 'unlock',
                            bodyId: body.spec.id,
                            title,
                          })
                        }
                      >
                        <LockOpenIcon className="h-3.5 w-3.5" />
                        <span>安全解锁</span>
                      </Button>
                    ) : null}

                    <Switch
                      checked={body.spec.enabled}
                      disabled={busy}
                      label={`启用或停用 ${title}`}
                      onCheckedChange={(checked) => void handleToggleEnabled(body, checked)}
                    />
                  </div>
                </div>

                {/* Row 2: calm live context + hot Cerebellum switcher + trace & secondary menu */}
                <div className="flex flex-wrap items-center justify-between gap-2.5 border-t border-hairline bg-wash px-4 py-2">
                  <div className="flex min-w-0 flex-1 items-center gap-2">
                    {boundBotId && boundBotLabel ? (
                      <button
                        type="button"
                        onClick={() => handleJumpToBot(boundBotId)}
                        title="前往分身对话查看大脑过程"
                        className="inline-flex max-w-[160px] shrink-0 cursor-pointer items-center gap-1 rounded-pill bg-elevated px-2 py-0.5 text-2xs font-medium text-secondary transition-colors outline-none hover:bg-accent-wash hover:text-accent"
                      >
                        <BotsIcon className="h-3 w-3 shrink-0" />
                        <span className="truncate">{boundBotLabel}</span>
                      </button>
                    ) : null}
                    <button
                      type="button"
                      onClick={() => onInspectBody(body.spec.id, 'live')}
                      className={cn(
                        'min-w-0 flex-1 cursor-pointer truncate text-left text-xs outline-none',
                        secondaryLine.tone === 'err' && 'text-err',
                        secondaryLine.tone === 'warn' && 'text-warn',
                        secondaryLine.tone === 'primary' && 'text-primary',
                        secondaryLine.tone === 'secondary' && 'text-secondary',
                        secondaryLine.tone === 'muted' && 'text-muted',
                      )}
                    >
                      {secondaryLine.text}
                    </button>
                  </div>

                  <div className="flex shrink-0 items-center gap-1.5">
                    {boundCerebellumCircuitOpen ? (
                      <StatusDot
                        tone="err"
                        tooltip="当前绑定的小脑已熔断，请前往「小脑」页签恢复"
                      />
                    ) : null}
                    <Select
                      value={selectVal}
                      onValueChange={(next) => void handleBindCerebellum(body, next)}
                      options={cerebellumOptions}
                      disabled={busy || !body.spec.enabled}
                      align="end"
                      label={`为 ${title} 切换小脑`}
                      className="h-7 w-[156px] bg-elevated text-2xs"
                    />
                    <IconButton
                      label="查看决策流"
                      tooltipSide="top"
                      onClick={() => onOpenTraceForBody(body.spec.id)}
                      className="h-7 w-7"
                    >
                      <PulseIcon className="h-3.5 w-3.5" />
                    </IconButton>
                    <Popover
                      open={openMenuId === body.spec.id}
                      onOpenChange={(open) => setOpenMenuId(open ? body.spec.id : null)}
                      align="end"
                      className="w-40 space-y-0.5 p-1"
                      trigger={
                        <IconButton label="更多操作" tooltipSide="top" className="h-7 w-7">
                          <MoreIcon className="h-4 w-4" />
                        </IconButton>
                      }
                    >
                      <MenuItem
                        icon={<CameraIcon className="h-3.5 w-3.5" />}
                        onClick={() => {
                          setOpenMenuId(null);
                          onInspectBody(body.spec.id, 'live', body.online);
                        }}
                      >
                        现场感知
                      </MenuItem>
                      <MenuItem
                        icon={<ConfigIcon className="h-3.5 w-3.5" />}
                        onClick={() => {
                          setOpenMenuId(null);
                          onInspectBody(body.spec.id, 'config');
                        }}
                      >
                        连接与配置
                      </MenuItem>
                      {body.online && !body.session.safety_locked ? (
                        <MenuItem
                          icon={<LockIcon className="h-3.5 w-3.5" />}
                          onClick={() => {
                            setOpenMenuId(null);
                            void handleSafetyLock(body);
                          }}
                        >
                          启用安全锁
                        </MenuItem>
                      ) : null}
                      {boundBotId ? (
                        <MenuItem
                          icon={<UnlinkIcon className="h-3.5 w-3.5" />}
                          onClick={() => {
                            setOpenMenuId(null);
                            setConfirmTarget({
                              kind: 'detach',
                              bodyId: body.spec.id,
                              title,
                            });
                          }}
                        >
                          断开分身
                        </MenuItem>
                      ) : null}
                      <MenuItem
                        icon={<TrashIcon className="h-3.5 w-3.5" />}
                        tone="danger"
                        onClick={() => {
                          setOpenMenuId(null);
                          setConfirmTarget({
                            kind: 'remove',
                            bodyId: body.spec.id,
                            title,
                          });
                        }}
                      >
                        删除身体
                      </MenuItem>
                    </Popover>
                  </div>
                </div>
              </article>
            );
          })}
        </div>
      )}

      <ConfirmDialog
        open={confirmTarget !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmTarget(null);
        }}
        title={
          confirmTarget?.kind === 'unlock'
            ? '解除安全锁'
            : confirmTarget?.kind === 'detach'
              ? '断开分身控制'
              : '删除身体'
        }
        confirmLabel={
          confirmTarget?.kind === 'unlock'
            ? '确认解锁'
            : confirmTarget?.kind === 'detach'
              ? '确认断开'
              : '确认删除'
        }
        tone={confirmTarget?.kind === 'unlock' ? 'primary' : 'danger'}
        busy={confirmBusy}
        onConfirm={handleConfirmAction}
      >
        {confirmTarget ? (
          <p className="text-xs leading-relaxed text-secondary">
            {confirmTarget.kind === 'unlock' ? (
              <>
                确定解除 <span className="font-medium text-primary">{confirmTarget.title}</span>{' '}
                的安全锁？解除后分身与小脑将恢复对该身体的动作控制权限。
              </>
            ) : confirmTarget.kind === 'detach' ? (
              <>
                确定断开 <span className="font-medium text-primary">{confirmTarget.title}</span>{' '}
                的分身控制？将立即回收当前独占租约并停止小脑循环。
              </>
            ) : (
              <>
                确定删除身体 <span className="font-medium text-primary">{confirmTarget.title}</span>
                ？将永久移除该身体配置、反向 WS 凭证及关联加密环境变量。
              </>
            )}
          </p>
        ) : null}
      </ConfirmDialog>
    </div>
  );
}
