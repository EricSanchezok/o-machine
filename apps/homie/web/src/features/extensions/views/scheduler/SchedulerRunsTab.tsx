import { useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { formatDateTime, formatRelativeTime } from '@/design/format';
import { CaretDownIcon, CaretRightIcon, HistoryClockIcon } from '@/design/icons';
import { Badge, Button, EmptyState, FilterChips, Skeleton, StatusDot } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  FIRED_REASON_LABELS,
  type JobRunRecord,
  RUN_OUTCOME_META,
  type RunListResponse,
  type RunOutcome,
} from '@/features/extensions/views/scheduler/types';

export interface SchedulerRunsTabProps {
  namespace: string;
  refreshTick: number;
  jobTitles: ReadonlyMap<string, string>;
  onInspectJob: (jobId: string) => void;
}

type RunOutcomeFilter = 'all' | 'dispatched' | 'failed' | 'deferred_quiet';

export function SchedulerRunsTab({
  namespace,
  refreshTick,
  jobTitles,
  onInspectJob,
}: SchedulerRunsTabProps) {
  const [outcomeFilter, setOutcomeFilter] = useState<RunOutcomeFilter>('all');
  const [runs, setRuns] = useState<JobRunRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [hasMore, setHasMore] = useState(false);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [expandedRunId, setExpandedRunId] = useState<string | null>(null);
  const [receiptOpenId, setReceiptOpenId] = useState<string | null>(null);

  const reqIdRef = useRef(0);
  const hasLoadedRef = useRef(false);
  const prevQueryKeyRef = useRef('');

  const loadRuns = useCallback(
    async (cursor?: string | null, append = false, silent = false) => {
      const reqId = ++reqIdRef.current;
      if (append) setLoadingMore(true);
      else if (!silent || !hasLoadedRef.current) setLoading(true);
      try {
        const payload: Record<string, unknown> = { limit: 30 };
        if (outcomeFilter !== 'all') payload.outcome = outcomeFilter as RunOutcome;
        if (cursor) payload.cursor = cursor;

        const res = await callExtensionJson<RunListResponse>(namespace, 'run.list', payload);
        if (reqId !== reqIdRef.current) return;
        hasLoadedRef.current = true;
        setRuns((prev) => (append ? [...prev, ...res.runs] : res.runs));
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
    [namespace, outcomeFilter],
  );

  useEffect(() => {
    const queryKey = `${namespace}:${outcomeFilter}`;
    const isQueryChange = prevQueryKeyRef.current !== queryKey;
    prevQueryKeyRef.current = queryKey;
    void refreshTick;
    void loadRuns(null, false, !isQueryChange);
    return () => {
      reqIdRef.current += 1;
    };
  }, [loadRuns, namespace, outcomeFilter, refreshTick]);

  return (
    <div className="space-y-4">
      <FilterChips
        size="xs"
        value={outcomeFilter}
        onValueChange={setOutcomeFilter}
        options={[
          { value: 'all', label: '全部' },
          { value: 'dispatched', label: '已执行' },
          { value: 'failed', label: '失败' },
          { value: 'deferred_quiet', label: '勿扰顺延' },
        ]}
      />

      {loading ? (
        <div className="space-y-2">
          <Skeleton className="h-14 w-full rounded-md" />
          <Skeleton className="h-14 w-full rounded-md" />
          <Skeleton className="h-14 w-full rounded-md" />
        </div>
      ) : runs.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<HistoryClockIcon className="h-7 w-7" />}
            label="暂无执行记录"
            className="py-14"
          />
        </div>
      ) : (
        <div className="space-y-2">
          {runs.map((run) => {
            const meta = RUN_OUTCOME_META[run.outcome];
            const expanded = expandedRunId === run.run_id;
            const title = jobTitles.get(run.job_id) ?? run.job_id;
            return (
              <div key={run.run_id} className="homie-row-luminous overflow-hidden rounded-md">
                <button
                  type="button"
                  onClick={() =>
                    setExpandedRunId((prev) => (prev === run.run_id ? null : run.run_id))
                  }
                  className="flex w-full cursor-pointer items-center justify-between gap-3 px-4 py-2.5 text-left outline-none transition-colors hover:bg-wash"
                >
                  <div className="flex min-w-0 items-center gap-2.5">
                    {expanded ? (
                      <CaretDownIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
                    ) : (
                      <CaretRightIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
                    )}
                    <StatusDot tone={meta.dotTone} tooltip={meta.label} />
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="truncate text-sm font-medium text-primary">{title}</span>
                        <Badge tone={meta.badgeTone} className="text-2xs">
                          {meta.label}
                        </Badge>
                        <span className="text-2xs text-muted">
                          {FIRED_REASON_LABELS[run.fired_reason]}
                        </span>
                      </div>
                      {run.error_message && !expanded ? (
                        <p className="mt-0.5 truncate text-xs text-err">{run.error_message}</p>
                      ) : null}
                    </div>
                  </div>

                  <span className="shrink-0 font-mono text-2xs text-muted tabular-nums">
                    {formatRelativeTime(run.fired_at_ms)}
                  </span>
                </button>

                {expanded ? (
                  <div className="space-y-2.5 border-t border-hairline bg-wash px-4 py-3 text-2xs">
                    <div className="flex flex-wrap items-center justify-between gap-2 text-muted">
                      <span>
                        计划 {formatDateTime(run.scheduled_for_ms)} · 实际{' '}
                        {formatDateTime(run.fired_at_ms)} · 耗时 {run.duration_ms} ms
                      </span>
                      <button
                        type="button"
                        onClick={() => onInspectJob(run.job_id)}
                        className="cursor-pointer font-medium text-accent outline-none hover:underline"
                      >
                        查看任务详情
                      </button>
                    </div>

                    {run.error_message ? (
                      <p className="rounded-sm bg-err-wash px-3 py-2 text-xs text-err">
                        {run.error_message}
                      </p>
                    ) : null}

                    {(run.receipt !== undefined && run.receipt !== null) ||
                    (run.signal_summary !== undefined && run.signal_summary !== null) ? (
                      <div className="space-y-1.5">
                        <button
                          type="button"
                          onClick={() =>
                            setReceiptOpenId((prev) => (prev === run.run_id ? null : run.run_id))
                          }
                          className="inline-flex cursor-pointer items-center gap-1 text-2xs text-muted outline-none transition-colors hover:text-primary"
                        >
                          {receiptOpenId === run.run_id ? (
                            <CaretDownIcon className="h-3 w-3" />
                          ) : (
                            <CaretRightIcon className="h-3 w-3" />
                          )}
                          <span>技术回执</span>
                        </button>
                        {receiptOpenId === run.run_id ? (
                          <pre className="homie-scroll max-h-40 overflow-auto rounded-sm bg-elevated p-2.5 font-mono text-2xs text-secondary">
                            {JSON.stringify(
                              run.signal_summary !== undefined && run.signal_summary !== null
                                ? { receipt: run.receipt, signal: run.signal_summary }
                                : run.receipt,
                              null,
                              2,
                            )}
                          </pre>
                        ) : null}
                      </div>
                    ) : null}
                  </div>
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
                onClick={() => void loadRuns(nextCursor, true)}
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
