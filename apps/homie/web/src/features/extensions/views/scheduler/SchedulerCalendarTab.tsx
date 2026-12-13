import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { CalendarIcon, DreamIcon, HeartbeatIcon } from '@/design/icons';
import { Badge, EmptyState, FilterChips, Skeleton, Switch } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type CalendarOccurrence,
  type CalendarResponse,
  formatJobDisplayTitle,
  formatLocalDateKey,
  formatLocalHHMM,
  HEARTBEAT_MANAGED_BY,
  TARGET_KIND_LABELS,
} from '@/features/extensions/views/scheduler/types';

export interface SchedulerCalendarTabProps {
  namespace: string;
  refreshTick: number;
  onInspectJob: (jobId: string) => void;
}

type HorizonDays = '7' | '14' | '30';

const DAY_MS = 24 * 60 * 60 * 1000;

function formatDayHeading(dateKey: string, todayKey: string, tomorrowKey: string): string {
  const parsed = new Date(`${dateKey}T12:00:00`);
  const md = parsed.toLocaleDateString('zh-CN', { month: 'long', day: 'numeric' });
  const weekday = parsed.toLocaleDateString('zh-CN', { weekday: 'short' });
  if (dateKey === todayKey) return `今天 · ${md}`;
  if (dateKey === tomorrowKey) return `明天 · ${md}`;
  return `${md} · ${weekday}`;
}

export function SchedulerCalendarTab({
  namespace,
  refreshTick,
  onInspectJob,
}: SchedulerCalendarTabProps) {
  const [horizon, setHorizon] = useState<HorizonDays>('7');
  const [includeManaged, setIncludeManaged] = useState(true);
  const [data, setData] = useState<CalendarResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const reqIdRef = useRef(0);
  const hasLoadedRef = useRef(false);
  const prevQueryKeyRef = useRef('');

  const loadCalendar = useCallback(
    async (silent = false) => {
      const reqId = ++reqIdRef.current;
      if (!silent || !hasLoadedRef.current) setLoading(true);
      try {
        const fromMs = Date.now();
        const toMs = fromMs + Number(horizon) * DAY_MS;
        const res = await callExtensionJson<CalendarResponse>(namespace, 'calendar', {
          from_ms: fromMs,
          to_ms: toMs,
          include_managed: includeManaged,
          limit: 200,
        });
        if (reqId !== reqIdRef.current) return;
        hasLoadedRef.current = true;
        setData(res);
      } catch (err) {
        if (reqId === reqIdRef.current) {
          toast.error(formatBridgeError(err));
        }
      } finally {
        if (reqId === reqIdRef.current) {
          setLoading(false);
        }
      }
    },
    [horizon, includeManaged, namespace],
  );

  useEffect(() => {
    const queryKey = `${namespace}:${horizon}:${includeManaged}`;
    const isQueryChange = prevQueryKeyRef.current !== queryKey;
    prevQueryKeyRef.current = queryKey;
    void refreshTick;
    void loadCalendar(!isQueryChange);
    return () => {
      reqIdRef.current += 1;
    };
  }, [horizon, includeManaged, loadCalendar, namespace, refreshTick]);

  const grouped = useMemo(() => {
    const items = data?.occurrences ?? [];
    const byDay = new Map<string, CalendarOccurrence[]>();
    for (const occ of items) {
      const key = formatLocalDateKey(occ.effective_at_ms);
      const list = byDay.get(key) ?? [];
      list.push(occ);
      byDay.set(key, list);
    }
    return Array.from(byDay.entries());
  }, [data?.occurrences]);

  const nowMs = Date.now();
  const todayKey = formatLocalDateKey(nowMs);
  const tomorrowKey = formatLocalDateKey(nowMs + DAY_MS);

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2.5">
        <FilterChips
          size="xs"
          value={horizon}
          onValueChange={setHorizon}
          options={[
            { value: '7', label: '未来 7 天' },
            { value: '14', label: '14 天' },
            { value: '30', label: '30 天' },
          ]}
        />

        <div className="flex items-center gap-2 text-xs text-secondary">
          <span>含主动心跳</span>
          <Switch
            checked={includeManaged}
            onCheckedChange={setIncludeManaged}
            label="日程中包含主动心跳"
          />
        </div>
      </div>

      {loading ? (
        <div className="space-y-2.5">
          <Skeleton className="h-20 w-full rounded-md" />
          <Skeleton className="h-20 w-full rounded-md" />
        </div>
      ) : grouped.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<CalendarIcon className="h-7 w-7" />}
            label={`未来 ${horizon} 天暂无已排期日程`}
            className="py-14"
          />
        </div>
      ) : (
        <div className="space-y-4">
          {grouped.map(([dateKey, items]) => (
            <section key={dateKey} className="space-y-1.5">
              <div className="flex items-center justify-between px-1">
                <h3 className="text-xs font-medium text-secondary">
                  {formatDayHeading(dateKey, todayKey, tomorrowKey)}
                </h3>
                <span className="font-mono text-2xs text-muted tabular-nums">
                  {items.length} 次
                </span>
              </div>

              <div className="homie-row-luminous divide-y divide-hairline overflow-hidden rounded-lg">
                {items.map((occ) => {
                  const isHeartbeat = occ.managed_by === HEARTBEAT_MANAGED_BY;
                  return (
                    <button
                      key={`${occ.job_id}:${occ.effective_at_ms}`}
                      type="button"
                      onClick={() => onInspectJob(occ.job_id)}
                      className="flex w-full cursor-pointer items-center justify-between gap-3 px-4 py-2.5 text-left outline-none transition-colors hover:bg-wash"
                    >
                      <div className="flex min-w-0 items-center gap-3">
                        <span className="w-12 shrink-0 font-mono text-xs font-medium text-primary tabular-nums">
                          {formatLocalHHMM(occ.effective_at_ms)}
                        </span>
                        <span className="flex min-w-0 items-center gap-2">
                          {isHeartbeat ? (
                            <HeartbeatIcon className="h-3.5 w-3.5 shrink-0 text-accent" />
                          ) : null}
                          <span className="truncate text-sm text-primary">
                            {formatJobDisplayTitle(occ.title, occ.managed_by, occ.key)}
                          </span>
                          <Badge tone="neutral" className="shrink-0 text-2xs">
                            {TARGET_KIND_LABELS[occ.target_kind] ?? occ.target_kind}
                          </Badge>
                        </span>
                      </div>

                      {occ.quiet_deferred ? (
                        <Badge tone="warn" className="shrink-0 text-2xs">
                          <DreamIcon className="h-3 w-3" />
                          <span>顺延自 {formatLocalHHMM(occ.scheduled_at_ms)}</span>
                        </Badge>
                      ) : null}
                    </button>
                  );
                })}
              </div>
            </section>
          ))}

          {data?.truncated ? (
            <p className="text-center text-2xs text-muted">
              仅展示前 {data.occurrences.length} 次排期
            </p>
          ) : null}
        </div>
      )}
    </div>
  );
}
