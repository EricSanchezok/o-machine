import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { selectBots, useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  CloseIcon,
  HeartbeatIcon,
  RefreshIcon,
  SchedulerIcon,
  SearchIcon,
  WarningIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  EmptyState,
  FilterChips,
  Input,
  Skeleton,
  StatusDot,
  Switch,
} from '@/design/primitives';
import {
  MetricStrip,
  type MetricStripItem,
} from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  formatCountdown,
  formatCronSummary,
  formatJobDisplayTitle,
  formatLocalDateTimeCompact,
  formatTargetLabel,
  formatTimezoneLabel,
  formatTriggerSummary,
  HEARTBEAT_MANAGED_BY,
  type JobListResponse,
  type JobRecord,
  type JobStatusFilter,
  type JobUpdateResponse,
  resolveJobDotState,
  type SchedulerStatusReport,
} from '@/features/extensions/views/scheduler/types';

export interface SchedulerJobsTabProps {
  namespace: string;
  extensionId: string | null;
  status: SchedulerStatusReport | null;
  refreshTick: number;
  onInspectJob: (jobId: string) => void;
  onMutated: () => void;
  onJobsLoaded?: (jobs: JobRecord[]) => void;
}

type UiStatusFilter = 'active_or_paused' | 'active' | 'paused' | 'ended';

const ENDED_STATUSES = new Set(['completed', 'cancelled']);

export function SchedulerJobsTab({
  namespace,
  extensionId,
  status,
  refreshTick,
  onInspectJob,
  onMutated,
  onJobsLoaded,
}: SchedulerJobsTabProps) {
  const bots = useHomieStore(selectBots);
  const botNames = useMemo(() => new Map(bots.map((b) => [b.id, b.name || b.id])), [bots]);

  const [filter, setFilter] = useState<UiStatusFilter>('active_or_paused');
  const [search, setSearch] = useState('');
  const [debouncedSearch, setDebouncedSearch] = useState('');
  const [jobs, setJobs] = useState<JobRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [hasMore, setHasMore] = useState(false);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loadingMore, setLoadingMore] = useState(false);

  const [togglingJobId, setTogglingJobId] = useState<string | null>(null);
  const [heartbeatBusy, setHeartbeatBusy] = useState(false);
  const [syncingTimezone, setSyncingTimezone] = useState(false);

  const localTimezone = useMemo(() => {
    try {
      const tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
      return typeof tz === 'string' && tz.trim().length > 0 ? tz.trim() : null;
    } catch {
      return null;
    }
  }, []);

  const showTimezoneSyncBanner = Boolean(
    extensionId &&
      status &&
      status.timezone_configured === false &&
      localTimezone &&
      localTimezone !== status.timezone,
  );

  async function handleSyncLocalTimezone() {
    if (!extensionId || !localTimezone || syncingTimezone) return;
    setSyncingTimezone(true);
    try {
      await homieBridge.patchExtensionConfig({
        id: extensionId,
        setJson: JSON.stringify({ default_timezone: localTimezone }),
        unset: [],
      });
      toast.success(`已将定时任务时区同步为 ${localTimezone}`);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSyncingTimezone(false);
    }
  }

  const reqIdRef = useRef(0);
  const hasLoadedRef = useRef(false);
  const prevQueryKeyRef = useRef('');

  useEffect(() => {
    const timer = window.setTimeout(() => setDebouncedSearch(search.trim()), 200);
    return () => window.clearTimeout(timer);
  }, [search]);

  const loadJobs = useCallback(
    async (cursor?: string | null, append = false, silent = false) => {
      const reqId = ++reqIdRef.current;
      if (append) setLoadingMore(true);
      else if (!silent || !hasLoadedRef.current) setLoading(true);
      try {
        const apiStatus: JobStatusFilter = filter === 'ended' ? 'all' : filter;
        const payload: Record<string, unknown> = {
          status: apiStatus,
          include_managed: false,
          limit: 50,
        };
        if (debouncedSearch) payload.search = debouncedSearch;
        if (cursor) payload.cursor = cursor;

        const res = await callExtensionJson<JobListResponse>(namespace, 'job.list', payload);
        if (reqId !== reqIdRef.current) return;
        const filtered =
          filter === 'ended'
            ? res.jobs.filter((j) => ENDED_STATUSES.has(j.status))
            : res.jobs.filter((j) => j.managed_by !== HEARTBEAT_MANAGED_BY);

        hasLoadedRef.current = true;
        setJobs((prev) => (append ? [...prev, ...filtered] : filtered));
        onJobsLoaded?.(filtered);
        setHasMore(res.has_more);
        setNextCursor(res.next_cursor ?? null);
      } catch (err) {
        if (reqId === reqIdRef.current) {
          toast.error(formatBridgeError(err));
        }
      } finally {
        if (reqId === reqIdRef.current) {
          setLoading(false);
          setLoadingMore(false);
        }
      }
    },
    [debouncedSearch, filter, namespace, onJobsLoaded],
  );

  useEffect(() => {
    const queryKey = `${namespace}:${filter}:${debouncedSearch}`;
    const isQueryChange = prevQueryKeyRef.current !== queryKey;
    prevQueryKeyRef.current = queryKey;
    void refreshTick;
    void loadJobs(null, false, !isQueryChange);
    return () => {
      reqIdRef.current += 1;
    };
  }, [debouncedSearch, filter, loadJobs, namespace, refreshTick]);

  const circuitOpenJobs = useMemo(
    () => jobs.filter((j) => j.status === 'paused' && j.pause_reason === 'circuit_open'),
    [jobs],
  );

  async function handleToggleJobPaused(job: JobRecord, nextActive: boolean) {
    if (togglingJobId) return;
    setTogglingJobId(job.id);
    try {
      await callExtensionJson<JobUpdateResponse>(namespace, 'job.update', {
        job_id: job.id,
        paused: !nextActive,
      });
      toast.success(nextActive ? `已恢复 ${job.title}` : `已暂停 ${job.title}`);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setTogglingJobId(null);
    }
  }

  async function handleToggleHeartbeat(nextEnabled: boolean) {
    if (!extensionId || heartbeatBusy) return;
    setHeartbeatBusy(true);
    try {
      await homieBridge.patchExtensionConfig({
        id: extensionId,
        setJson: JSON.stringify({ heartbeat_enabled: nextEnabled }),
        unset: [],
      });
      toast.success(nextEnabled ? '已开启主动心跳' : '已关闭主动心跳');
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setHeartbeatBusy(false);
    }
  }

  const hb = status?.heartbeat ?? null;
  const heartbeatActiveOffset = hb?.enabled && hb.job_id ? 1 : 0;
  const userActiveCount = status ? Math.max(0, status.counts.active - heartbeatActiveOffset) : 0;
  const userPausedCount = status?.counts.paused ?? 0;
  const userEndedCount = status ? status.counts.completed + status.counts.cancelled : 0;

  const metricItems: MetricStripItem[] = status
    ? [
        { value: status.counts.active, label: '运行中' },
        ...(status.counts.paused > 0 ? [{ value: status.counts.paused, label: '已暂停' }] : []),
        { value: formatTimezoneLabel(status.timezone), label: '时区' },
        ...(status.quiet_hours_enabled
          ? [
              {
                value: status.quiet_hours_window,
                label: status.quiet_hours_active ? '勿扰中' : '勿扰',
                muted: !status.quiet_hours_active,
              },
            ]
          : []),
      ]
    : [];

  return (
    <div className="space-y-4">
      {/* Calm Single-Line Fleet Summary */}
      {status ? (
        <MetricStrip
          items={metricItems}
          right={
            status.next_job ? (
              <button
                type="button"
                onClick={() => onInspectJob(status.next_job?.job_id ?? '')}
                className="inline-flex cursor-pointer items-center gap-1.5 text-2xs text-secondary outline-none transition-colors hover:text-primary"
              >
                <span className="max-w-[160px] truncate">
                  {formatJobDisplayTitle(
                    status.next_job.title,
                    status.next_job.job_id === hb?.job_id ? HEARTBEAT_MANAGED_BY : null,
                  )}
                </span>
                <span className="font-mono text-muted tabular-nums">
                  · {formatCountdown(status.next_job.next_fire_in_secs)}
                </span>
              </button>
            ) : null
          }
        />
      ) : null}

      {/* Unconfigured UTC Fallback Warning Banner with 1-Click Local Timezone Sync */}
      {showTimezoneSyncBanner && localTimezone && status ? (
        <div className="flex flex-wrap items-center justify-between gap-2.5 rounded-md bg-warn-wash px-3.5 py-2.5 text-xs text-warn">
          <div className="flex min-w-0 items-center gap-2">
            <WarningIcon className="h-4 w-4 shrink-0" />
            <span className="truncate">
              当前未配置默认时区，正在回退使用{' '}
              <span className="font-mono font-medium">{status.timezone}</span>（本机为{' '}
              <span className="font-mono font-medium">{localTimezone}</span>）
            </span>
          </div>
          <Button
            size="sm"
            variant="soft"
            disabled={syncingTimezone}
            onClick={() => void handleSyncLocalTimezone()}
          >
            <span>{syncingTimezone ? '同步中…' : '同步本机时区'}</span>
          </Button>
        </div>
      ) : null}

      {/* Circuit-Breaker Alert Strip */}
      {circuitOpenJobs.length > 0 ? (
        <section className="space-y-1.5">
          {circuitOpenJobs.map((job) => (
            <div
              key={job.id}
              className="flex flex-wrap items-center justify-between gap-2.5 rounded-md bg-err-wash px-3.5 py-2.5 text-xs text-err"
            >
              <div className="flex min-w-0 items-center gap-2">
                <WarningIcon className="h-4 w-4 shrink-0" />
                <span className="truncate font-medium">{job.title}</span>
                <span className="truncate opacity-90">
                  连续失败 {job.consecutive_failures} 次已自动熔断暂停
                </span>
              </div>
              <Button
                size="sm"
                variant="soft"
                disabled={togglingJobId === job.id}
                onClick={() => void handleToggleJobPaused(job, true)}
              >
                <RefreshIcon className="h-3.5 w-3.5" />
                <span>恢复</span>
              </Button>
            </div>
          ))}
        </section>
      ) : null}

      {/* Managed Proactive Heartbeat Card (clean status + switch; detail & manual run live in sheet) */}
      {hb ? (
        <div className="homie-row-luminous flex items-center justify-between gap-3 rounded-md px-4 py-3">
          <button
            type="button"
            disabled={!hb.job_id}
            onClick={() => {
              if (hb.job_id) onInspectJob(hb.job_id);
            }}
            className="flex min-w-0 flex-1 cursor-pointer items-center gap-3 text-left outline-none disabled:cursor-default"
          >
            <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-wash text-accent">
              <HeartbeatIcon className="h-4 w-4" />
            </span>
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-2">
                <span className="text-sm font-medium text-primary">主动心跳</span>
                <span className="text-2xs text-muted">
                  {hb.enabled ? formatCronSummary(hb.cron) : '已关闭'}
                </span>
              </div>
              {hb.enabled && hb.next_fire_at ? (
                <p className="mt-0.5 truncate text-xs text-muted">
                  下次 {formatLocalDateTimeCompact(hb.next_fire_at)}
                </p>
              ) : null}
            </div>
          </button>

          {extensionId ? (
            <Switch
              checked={hb.enabled}
              disabled={heartbeatBusy}
              onCheckedChange={(checked) => void handleToggleHeartbeat(checked)}
              label="开关主动心跳"
            />
          ) : null}
        </div>
      ) : null}

      {/* Filter & Search Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2.5">
        <FilterChips
          size="xs"
          value={filter}
          onValueChange={setFilter}
          options={[
            {
              value: 'active_or_paused',
              label: '进行中',
              count: status ? userActiveCount + userPausedCount : undefined,
            },
            { value: 'active', label: '运行中', count: status ? userActiveCount : undefined },
            { value: 'paused', label: '已暂停', count: status ? userPausedCount : undefined },
            { value: 'ended', label: '已结束', count: status ? userEndedCount : undefined },
          ]}
        />

        <div className="relative w-52">
          <SearchIcon className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
          <Input
            value={search}
            onChange={(ev) => setSearch(ev.target.value)}
            placeholder="搜索任务…"
            className="h-8 rounded-pill pr-7 pl-8 text-xs"
          />
          {search ? (
            <button
              type="button"
              aria-label="清空搜索"
              onClick={() => setSearch('')}
              className="absolute top-1/2 right-2 flex h-4.5 w-4.5 -translate-y-1/2 cursor-pointer items-center justify-center rounded-pill text-muted outline-none hover:bg-wash-hover hover:text-primary"
            >
              <CloseIcon className="h-3 w-3" />
            </button>
          ) : null}
        </div>
      </div>

      {/* User / Bot Jobs List */}
      {loading ? (
        <div className="space-y-2">
          <Skeleton className="h-16 w-full rounded-md" />
          <Skeleton className="h-16 w-full rounded-md" />
          <Skeleton className="h-16 w-full rounded-md" />
        </div>
      ) : jobs.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<SchedulerIcon className="h-7 w-7" />}
            label={debouncedSearch ? '没有匹配的定时任务' : '暂无定时任务'}
            className="py-14"
          />
        </div>
      ) : (
        <div className="space-y-2">
          {jobs.map((job) => {
            const dot = resolveJobDotState(job);
            const isLive = job.status === 'active' || job.status === 'paused';
            const countdown = job.status === 'active' ? formatCountdown(job.next_fire_in_secs) : '';

            return (
              <div
                key={job.id}
                className={cn(
                  'homie-row-luminous flex items-center justify-between gap-3 rounded-md px-4 py-3 transition-colors',
                  !isLive && 'opacity-65',
                )}
              >
                <button
                  type="button"
                  onClick={() => onInspectJob(job.id)}
                  className="flex min-w-0 flex-1 cursor-pointer items-center gap-3 text-left outline-none"
                >
                  <StatusDot tone={dot.tone} tooltip={dot.label} />
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span
                        className={cn(
                          'truncate text-sm font-medium',
                          job.status === 'active' ? 'text-primary' : 'text-secondary',
                        )}
                      >
                        {job.title}
                      </span>
                      <Badge tone="neutral" className="text-2xs">
                        {formatTargetLabel(job.target, botNames)}
                      </Badge>
                      {job.status === 'paused' && job.pause_reason === 'circuit_open' ? (
                        <Badge tone="err" className="text-2xs">
                          已熔断
                        </Badge>
                      ) : job.status === 'completed' ? (
                        <Badge tone="neutral" className="text-2xs">
                          已完成
                        </Badge>
                      ) : job.status === 'cancelled' ? (
                        <Badge tone="neutral" className="text-2xs">
                          已取消
                        </Badge>
                      ) : null}
                      {(job.tags ?? []).slice(0, 2).map((tag) => (
                        <span
                          key={tag}
                          className="rounded-pill bg-wash px-1.5 py-0.5 font-mono text-2xs text-muted"
                        >
                          #{tag}
                        </span>
                      ))}
                    </div>

                    <div className="mt-0.5 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-xs text-muted">
                      <span>{formatTriggerSummary(job.trigger)}</span>
                      {countdown ? (
                        <>
                          <span aria-hidden="true">·</span>
                          <span className="font-mono text-secondary tabular-nums">{countdown}</span>
                        </>
                      ) : job.next_fire_at && job.status === 'active' ? (
                        <>
                          <span aria-hidden="true">·</span>
                          <span className="font-mono tabular-nums">
                            {formatLocalDateTimeCompact(job.next_fire_at)}
                          </span>
                        </>
                      ) : job.pending_coalesce && job.status === 'active' ? (
                        <>
                          <span aria-hidden="true">·</span>
                          <span className="text-secondary">空闲后补发</span>
                        </>
                      ) : null}
                      {job.run_count > 0 ? (
                        <>
                          <span aria-hidden="true">·</span>
                          <span className="tabular-nums">已执行 {job.run_count} 次</span>
                        </>
                      ) : null}
                    </div>
                  </div>
                </button>

                {isLive ? (
                  <Switch
                    checked={job.status === 'active'}
                    disabled={togglingJobId === job.id}
                    onCheckedChange={(checked) => void handleToggleJobPaused(job, checked)}
                    label={`开关任务 ${job.title}`}
                  />
                ) : null}
              </div>
            );
          })}

          {hasMore && nextCursor ? (
            <div className="flex justify-center pt-1">
              <Button
                size="sm"
                variant="soft"
                disabled={loadingMore}
                onClick={() => void loadJobs(nextCursor, true)}
              >
                {loadingMore ? '加载中…' : '加载更多'}
              </Button>
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
}
