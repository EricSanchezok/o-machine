import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import { formatRelativeTime } from '@/design/format';
import {
  CaretDownIcon,
  CaretRightIcon,
  EmbodiedIcon,
  PauseIcon,
  PlayIcon,
  PulseIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  EmptyState,
  FilterChips,
  Select,
  type SelectOption,
  Skeleton,
  StatusDot,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type BodySummary,
  type CerebellumSummary,
  isBodyActive,
  resolveBodyDisplayName,
  resolveCerebellumDisplayName,
  resolveExecuteStatusLabel,
  resolveTraceDispositionMeta,
  type SessionTraceEntry,
  type SessionTraceResponse,
} from '@/features/extensions/views/embodied/types';

export interface EmbodiedTraceTabProps {
  namespace: string;
  bodies: BodySummary[];
  cerebellums: CerebellumSummary[];
  selectedBodyId: string | null;
  onSelectBodyId: (bodyId: string) => void;
  refreshTick: number;
  onGoAddBody: () => void;
}

type TraceFilter = 'all' | 'switches' | 'escalations';

const MAX_TRACE_ENTRIES = 200;
const FOLLOW_INTERVAL_MS = 1200;

export function EmbodiedTraceTab({
  namespace,
  bodies,
  cerebellums,
  selectedBodyId,
  onSelectBodyId,
  refreshTick,
  onGoAddBody,
}: EmbodiedTraceTabProps) {
  const cerebellumNames = useMemo(
    () => new Map(cerebellums.map((c) => [c.spec.id, resolveCerebellumDisplayName(c)])),
    [cerebellums],
  );
  const [filter, setFilter] = useState<TraceFilter>('all');
  const [following, setFollowing] = useState(true);
  const [entries, setEntries] = useState<SessionTraceEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [expandedSeq, setExpandedSeq] = useState<number | null>(null);

  const reqIdRef = useRef(0);
  const latestSeqRef = useRef(0);
  const loadedBodyIdRef = useRef<string | null>(null);

  // Order active & online bodies first for quick selection
  const sortedBodies = useMemo(() => {
    return [...bodies].sort((a, b) => {
      const score = (item: BodySummary) =>
        isBodyActive(item) ? 3 : item.online ? 2 : item.spec.enabled ? 1 : 0;
      return score(b) - score(a) || a.spec.id.localeCompare(b.spec.id);
    });
  }, [bodies]);

  const effectiveBodyId = useMemo(() => {
    if (selectedBodyId && bodies.some((b) => b.spec.id === selectedBodyId)) {
      return selectedBodyId;
    }
    return sortedBodies[0]?.spec.id ?? null;
  }, [bodies, selectedBodyId, sortedBodies]);

  const selectedBody = useMemo(
    () => bodies.find((b) => b.spec.id === effectiveBodyId) ?? null,
    [bodies, effectiveBodyId],
  );

  const bodyOptions = useMemo<SelectOption[]>(
    () =>
      sortedBodies.map((b) => ({
        value: b.spec.id,
        label: resolveBodyDisplayName(b),
        description: b.online ? (isBodyActive(b) ? '运行中' : '在线') : '离线',
      })),
    [sortedBodies],
  );

  const loadFullTrace = useCallback(
    async (targetBodyId: string, silent = false) => {
      const reqId = ++reqIdRef.current;
      if (!silent) setLoading(true);
      try {
        const res = await callExtensionJson<SessionTraceResponse>(namespace, 'session.trace', {
          body_id: targetBodyId,
          limit: 120,
        });
        if (reqId !== reqIdRef.current) return;
        latestSeqRef.current = res.latest_step_sequence;
        // Backend returns oldest -> newest; surface newest first for live scanning
        setEntries([...res.entries].reverse().slice(0, MAX_TRACE_ENTRIES));
      } catch (err) {
        if (reqId === reqIdRef.current && !silent) {
          toast.error(formatBridgeError(err));
        }
      } finally {
        if (reqId === reqIdRef.current) {
          setLoading(false);
        }
      }
    },
    [namespace],
  );

  // Initial & explicit-refresh load when target body changes; preserve expanded row on same-body refreshTick
  useEffect(() => {
    if (!effectiveBodyId) {
      setEntries([]);
      setLoading(false);
      latestSeqRef.current = 0;
      loadedBodyIdRef.current = null;
      return;
    }
    const isSameBody = loadedBodyIdRef.current === effectiveBodyId;
    loadedBodyIdRef.current = effectiveBodyId;
    if (!isSameBody) {
      setExpandedSeq(null);
    }
    void refreshTick;
    void loadFullTrace(effectiveBodyId, isSameBody);
    return () => {
      reqIdRef.current += 1;
    };
  }, [effectiveBodyId, loadFullTrace, refreshTick]);

  // Incremental cursor follow via chained setTimeout (zero overlap, pauses when hidden)
  useEffect(() => {
    if (!following || !effectiveBodyId || !selectedBody?.online) return;
    let cancelled = false;
    let timerId: number | null = null;

    const scheduleNext = () => {
      if (cancelled || document.hidden) return;
      timerId = window.setTimeout(() => {
        timerId = null;
        void pollOnce();
      }, FOLLOW_INTERVAL_MS);
    };

    const pollOnce = async () => {
      if (cancelled || document.hidden) return;
      try {
        const afterSeq = latestSeqRef.current;
        const payload: Record<string, unknown> = {
          body_id: effectiveBodyId,
          limit: 60,
        };
        if (afterSeq > 0) payload.after_step_sequence = afterSeq;

        const res = await callExtensionJson<SessionTraceResponse>(
          namespace,
          'session.trace',
          payload,
        );
        if (cancelled) return;
        if (res.entries.length > 0) {
          latestSeqRef.current = Math.max(latestSeqRef.current, res.latest_step_sequence);
          const incomingNewestFirst = [...res.entries].reverse();
          setEntries((prev) => {
            const seen = new Set(prev.map((e) => e.step_sequence));
            const fresh = incomingNewestFirst.filter((e) => !seen.has(e.step_sequence));
            if (fresh.length === 0) return prev;
            return [...fresh, ...prev].slice(0, MAX_TRACE_ENTRIES);
          });
        }
      } catch {
        // Silent during background follow ticks; user sees explicit errors on manual refresh
      } finally {
        scheduleNext();
      }
    };

    const handleVisibilityChange = () => {
      if (document.hidden) {
        if (timerId !== null) {
          window.clearTimeout(timerId);
          timerId = null;
        }
      } else if (timerId === null && !cancelled) {
        scheduleNext();
      }
    };

    document.addEventListener('visibilitychange', handleVisibilityChange);
    scheduleNext();

    return () => {
      cancelled = true;
      document.removeEventListener('visibilitychange', handleVisibilityChange);
      if (timerId !== null) {
        window.clearTimeout(timerId);
      }
    };
  }, [effectiveBodyId, following, namespace, selectedBody?.online]);

  // Compute action-switch set by comparing each entry to its immediate predecessor (index + 1 in newest-first order)
  const switchedSeqs = useMemo(() => {
    const set = new Set<number>();
    for (let i = 0; i < entries.length; i += 1) {
      const cur = entries[i];
      const prev = entries[i + 1];
      if (!cur) continue;
      if (cur.disposition === 'preempted') {
        set.add(cur.step_sequence);
      } else if (
        cur.disposition === 'executed' &&
        cur.selected_option_id &&
        prev?.selected_option_id !== cur.selected_option_id
      ) {
        set.add(cur.step_sequence);
      }
    }
    return set;
  }, [entries]);

  const visibleEntries = useMemo(() => {
    if (filter === 'all') return entries;
    if (filter === 'escalations') {
      return entries.filter(
        (e) =>
          Boolean(e.escalation_code) ||
          e.disposition === 'halted_by_escalation' ||
          e.disposition === 'step_failed',
      );
    }
    return entries.filter((e) => switchedSeqs.has(e.step_sequence));
  }, [entries, filter, switchedSeqs]);

  if (bodies.length === 0) {
    return (
      <div className="homie-row-luminous rounded-lg">
        <EmptyState
          icon={<EmbodiedIcon className="h-7 w-7" />}
          label="请先添加具身身体后再查看决策流"
          action={
            <Button size="sm" variant="primary" onClick={onGoAddBody}>
              前往添加身体
            </Button>
          }
          className="py-16"
        />
      </div>
    );
  }

  return (
    <div className="space-y-4">
      {/* Top control bar: Body selector + FilterChips + Live Follow toggle */}
      <div className="flex flex-wrap items-center justify-between gap-2.5">
        <div className="flex flex-wrap items-center gap-2">
          {effectiveBodyId ? (
            <Select
              value={effectiveBodyId}
              onValueChange={onSelectBodyId}
              options={bodyOptions}
              label="选择身体"
              className="w-[176px]"
            />
          ) : null}

          <FilterChips
            size="xs"
            value={filter}
            onValueChange={setFilter}
            options={[
              { value: 'all', label: '全部', count: entries.length },
              { value: 'switches', label: '动作切换' },
              { value: 'escalations', label: '上报 / 异常' },
            ]}
          />
        </div>

        <button
          type="button"
          onClick={() => setFollowing((v) => !v)}
          className={cn(
            'inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-pill px-3 text-xs font-medium transition-colors outline-none',
            following && selectedBody?.online
              ? 'bg-accent-wash text-accent'
              : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
          )}
        >
          {following ? (
            <PauseIcon className="h-3 w-3 shrink-0" />
          ) : (
            <PlayIcon className="h-3 w-3 shrink-0" />
          )}
          <span>{following ? (selectedBody?.online ? '实时跟随中' : '等待在线') : '已暂停'}</span>
        </button>
      </div>

      {/* Quiet active Directive context strip */}
      {selectedBody?.session.directive ? (
        <div className="homie-row-luminous flex flex-wrap items-center justify-between gap-2 rounded-md px-3.5 py-2 text-xs">
          <div className="flex min-w-0 flex-1 items-center gap-2">
            <span className="shrink-0 text-2xs text-muted">当前指令</span>
            <span className="truncate text-primary">{selectedBody.session.directive.intent}</span>
          </div>
          <div className="flex shrink-0 items-center gap-2 text-2xs text-muted tabular-nums">
            {selectedBody.session.active_cerebellum_id ? (
              <>
                <span>
                  {cerebellumNames.get(selectedBody.session.active_cerebellum_id) ??
                    selectedBody.session.active_cerebellum_id}
                </span>
                <span aria-hidden="true" className="text-muted/60">
                  ·
                </span>
              </>
            ) : null}
            <span className="font-mono">共 {selectedBody.session.total_steps} 步</span>
          </div>
        </div>
      ) : null}

      {/* Chronological expandable trace rows (matching SchedulerRunsTab visual density) */}
      {loading ? (
        <div className="space-y-2">
          <Skeleton className="h-12 w-full rounded-md" />
          <Skeleton className="h-12 w-full rounded-md" />
          <Skeleton className="h-12 w-full rounded-md" />
        </div>
      ) : visibleEntries.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<PulseIcon className="h-7 w-7" />}
            label={
              entries.length === 0
                ? '暂无决策记录，分身下达指令并启动小脑后将实时呈现'
                : '当前筛选下暂无匹配的决策记录'
            }
            className="py-14"
          />
        </div>
      ) : (
        <div className="space-y-1.5">
          {visibleEntries.map((entry) => {
            const meta = resolveTraceDispositionMeta(entry.disposition);
            const expanded = expandedSeq === entry.step_sequence;
            const isSwitched = switchedSeqs.has(entry.step_sequence);
            const hasEscalation = Boolean(entry.escalation_code);
            const isSafetyRejected = entry.execute_status === 'safety_rejected';
            const dotTone =
              entry.disposition === 'step_failed' || isSafetyRejected
                ? 'err'
                : hasEscalation
                  ? 'warn'
                  : meta.dotTone;

            const headline = entry.selected_option_id
              ? entry.selected_option_id
              : hasEscalation
                ? `上报大脑 · ${entry.escalation_code}`
                : `步骤 #${entry.step_sequence}`;

            const pillLabel = isSafetyRejected
              ? '安全拦截'
              : hasEscalation
                ? `上报 · ${entry.escalation_code}`
                : meta.showPill
                  ? meta.label
                  : isSwitched
                    ? '切换'
                    : null;

            const pillTone = isSafetyRejected
              ? 'err'
              : hasEscalation
                ? 'warn'
                : meta.showPill
                  ? meta.badgeTone
                  : ('accent' as const);

            const confidencePct =
              typeof entry.top1_probability === 'number'
                ? `${Math.round(entry.top1_probability * 100)}%`
                : null;

            const axisEntries = Object.entries(entry.axis_choices ?? {});

            return (
              <div
                key={entry.step_sequence}
                className="homie-row-luminous overflow-hidden rounded-md"
              >
                <button
                  type="button"
                  onClick={() =>
                    setExpandedSeq((prev) =>
                      prev === entry.step_sequence ? null : entry.step_sequence,
                    )
                  }
                  className="flex w-full cursor-pointer items-center justify-between gap-3 px-4 py-2.5 text-left outline-none transition-colors hover:bg-wash"
                >
                  <div className="flex min-w-0 items-center gap-2.5">
                    {expanded ? (
                      <CaretDownIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
                    ) : (
                      <CaretRightIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
                    )}
                    <StatusDot tone={dotTone} tooltip={meta.label} />
                    <div className="flex min-w-0 flex-wrap items-center gap-2">
                      <span className="truncate font-mono text-xs font-medium text-primary">
                        {headline}
                      </span>
                      {pillLabel ? (
                        <Badge tone={pillTone} className="text-2xs">
                          {pillLabel}
                        </Badge>
                      ) : null}
                      {entry.note && !expanded ? (
                        <span className="max-w-[200px] truncate text-2xs text-muted">
                          {entry.note}
                        </span>
                      ) : null}
                    </div>
                  </div>

                  <div className="flex shrink-0 items-center gap-3 font-mono text-2xs text-muted tabular-nums">
                    {confidencePct ? <span>{confidencePct}</span> : null}
                    <span>{entry.latency_ms} ms</span>
                    <span>{formatRelativeTime(entry.timestamp_ms)}</span>
                  </div>
                </button>

                {expanded ? (
                  <div className="space-y-2 border-t border-hairline bg-wash px-4 py-3 text-2xs">
                    <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-muted">
                      <span className="font-mono">步序 #{entry.step_sequence}</span>
                      <span className="font-mono">指令 v{entry.directive_revision}</span>
                      <span>
                        小脑 {cerebellumNames.get(entry.cerebellum_id) ?? entry.cerebellum_id}
                      </span>
                      <span>判定 {meta.label}</span>
                      {entry.execute_status ? (
                        <span>回执 {resolveExecuteStatusLabel(entry.execute_status)}</span>
                      ) : null}
                      {typeof entry.frame_age_ms === 'number' ? (
                        <span className="font-mono">帧龄 {entry.frame_age_ms} ms</span>
                      ) : null}
                      {typeof entry.top1_probability === 'number' ||
                      typeof entry.normalized_entropy === 'number' ? (
                        <span className="font-mono">
                          置信{' '}
                          {typeof entry.top1_probability === 'number'
                            ? `${Math.round(entry.top1_probability * 100)}%`
                            : '—'}
                          {' / 熵 '}
                          {typeof entry.normalized_entropy === 'number'
                            ? entry.normalized_entropy.toFixed(2)
                            : '—'}
                        </span>
                      ) : null}
                    </div>

                    {axisEntries.length > 0 ? (
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="text-muted">辅助轴：</span>
                        {axisEntries.map(([axis, val]) => (
                          <Badge key={axis} tone="neutral" className="font-mono text-2xs">
                            {axis}={val}
                          </Badge>
                        ))}
                      </div>
                    ) : null}

                    {entry.escalation_code ? (
                      <p className="rounded-sm bg-warn-wash px-2.5 py-1.5 text-warn">
                        上报大脑：{entry.escalation_code}
                        {entry.note ? ` — ${entry.note}` : ''}
                      </p>
                    ) : entry.note ? (
                      <p
                        className={cn(
                          'rounded-sm px-2.5 py-1.5',
                          entry.disposition === 'step_failed'
                            ? 'bg-err-wash text-err'
                            : 'bg-elevated text-secondary',
                        )}
                      >
                        {entry.note}
                      </p>
                    ) : null}
                  </div>
                ) : null}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
