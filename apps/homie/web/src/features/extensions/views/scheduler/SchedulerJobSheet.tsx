import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { selectBots, useHomieStore } from '@/bridge/store';
import { formatDateTime, formatRelativeTime } from '@/design/format';
import {
  CaretDownIcon,
  CaretRightIcon,
  DreamIcon,
  EditIcon,
  PauseIcon,
  PlayIcon,
  TrashIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  Dialog,
  EmptyState,
  InlineConfirm,
  Skeleton,
  StatusDot,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  FIRED_REASON_LABELS,
  formatCountdown,
  formatJobDisplayTitle,
  formatLocalScheduleSlot,
  formatTargetLabel,
  formatTriggerSummary,
  HEARTBEAT_MANAGED_BY,
  type JobCancelResponse,
  type JobGetResponse,
  type JobRecord,
  type JobTriggerResponse,
  type JobUpdateResponse,
  MISFIRE_POLICY_LABELS,
  OVERLAP_POLICY_LABELS,
  PRIORITY_LABELS,
  QUIET_POLICY_LABELS,
  RUN_OUTCOME_META,
  resolveJobDotState,
} from '@/features/extensions/views/scheduler/types';

export interface SchedulerJobSheetProps {
  namespace: string | null;
  jobId: string | null;
  refreshTick: number;
  onClose: () => void;
  onEditJob: (job: JobRecord) => void;
  onMutated: () => void;
}

/**
 * Right-slide inspection sheet backed by `scheduler.job.get`.
 * Exposes next predicted fire times, full prompt/target payload, dry-run preview, immediate manual
 * trigger, pause/resume, and inline-confirmed cancellation (while honoring `managed_by` guards).
 */
export function SchedulerJobSheet({
  namespace,
  jobId,
  refreshTick,
  onClose,
  onEditJob,
  onMutated,
}: SchedulerJobSheetProps) {
  const bots = useHomieStore(selectBots);
  const botNames = useMemo(() => new Map(bots.map((b) => [b.id, b.name || b.id])), [bots]);

  const [data, setData] = useState<JobGetResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [showSystemPrompt, setShowSystemPrompt] = useState(false);
  const reqIdRef = useRef(0);
  const lastJobIdRef = useRef<string | null>(null);

  const loadJob = useCallback(
    async (id: string) => {
      const reqId = ++reqIdRef.current;
      if (!namespace) return;
      setLoading(true);
      try {
        const res = await callExtensionJson<JobGetResponse>(namespace, 'job.get', { job_id: id });
        if (reqId !== reqIdRef.current) return;
        setData(res);
      } catch (err) {
        if (reqId === reqIdRef.current) {
          toast.error(formatBridgeError(err));
          setData(null);
        }
      } finally {
        if (reqId === reqIdRef.current) {
          setLoading(false);
        }
      }
    },
    [namespace],
  );

  useEffect(() => {
    if (!jobId) {
      reqIdRef.current += 1;
      lastJobIdRef.current = null;
      setData(null);
      setShowSystemPrompt(false);
      return;
    }
    if (lastJobIdRef.current !== jobId) {
      lastJobIdRef.current = jobId;
      setData(null);
      setShowSystemPrompt(false);
    }
    void refreshTick;
    void loadJob(jobId);
    return () => {
      reqIdRef.current += 1;
    };
  }, [jobId, loadJob, refreshTick]);

  const job = data?.job ?? null;
  const isManaged = Boolean(job?.managed_by);
  const isHeartbeat = job?.managed_by === HEARTBEAT_MANAGED_BY;
  const isLive = job ? job.status === 'active' || job.status === 'paused' : false;
  const displayTitle = job ? formatJobDisplayTitle(job.title, job.managed_by, job.key) : '任务详情';

  async function handleRunNow() {
    if (!namespace || !job || busy) return;
    setBusy(true);
    try {
      await callExtensionJson<JobTriggerResponse>(namespace, 'job.trigger', {
        job_id: job.id,
        bypass_quiet: true,
        dry_run: false,
      });
      toast.success(`已立即执行 ${displayTitle}`);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleTogglePause() {
    if (!namespace || !job || busy || isManaged) return;
    setBusy(true);
    try {
      const nextPaused = job.status === 'active';
      await callExtensionJson<JobUpdateResponse>(namespace, 'job.update', {
        job_id: job.id,
        paused: nextPaused,
      });
      toast.success(nextPaused ? '已暂停任务' : '已恢复任务');
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusy(false);
    }
  }

  async function handleCancelJob() {
    if (!namespace || !job || busy || isManaged) return;
    setBusy(true);
    try {
      await callExtensionJson<JobCancelResponse>(namespace, 'job.cancel', { job_id: job.id });
      toast.success(`已取消 ${job.title}`);
      onMutated();
      onClose();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusy(false);
    }
  }

  const dot = job ? resolveJobDotState(job) : null;

  return (
    <Dialog
      open={jobId !== null}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      variant="sheet"
      title={displayTitle}
      description={job ? formatTriggerSummary(job.trigger) : undefined}
      className="w-[min(500px,calc(100%-24px))]"
      footer={
        job ? (
          <div className="flex w-full items-center justify-between gap-2">
            {isLive && !isManaged ? (
              <InlineConfirm
                resetKey={job.id}
                confirmLabel="确认取消任务"
                busyLabel="取消中…"
                busy={busy}
                onConfirm={handleCancelJob}
                trigger={(arm) => (
                  <Button
                    variant="ghost"
                    size="sm"
                    onClick={arm}
                    className="text-err hover:bg-err-wash hover:text-err"
                  >
                    <TrashIcon className="h-3.5 w-3.5" />
                    <span>取消任务</span>
                  </Button>
                )}
              />
            ) : (
              <span />
            )}

            <Button variant="ghost" size="sm" onClick={onClose}>
              关闭
            </Button>
          </div>
        ) : undefined
      }
    >
      {loading && !data ? (
        <div className="space-y-3">
          <Skeleton className="h-12 w-full rounded-md" />
          <Skeleton className="h-24 w-full rounded-md" />
          <Skeleton className="h-28 w-full rounded-md" />
        </div>
      ) : !job || !dot || !data ? (
        <EmptyState label="无法加载该任务详情" className="py-16" />
      ) : (
        <div className="space-y-4">
          {/* Status & Action Strip */}
          <div className="homie-row-luminous flex flex-wrap items-center justify-between gap-2 rounded-md px-3.5 py-2.5">
            <div className="flex min-w-0 items-center gap-2">
              <StatusDot tone={dot.tone} tooltip={dot.label} />
              <Badge
                tone={
                  job.status === 'active'
                    ? 'ok'
                    : job.pause_reason === 'circuit_open'
                      ? 'err'
                      : 'neutral'
                }
              >
                {dot.label}
              </Badge>
              <Badge tone="neutral">{formatTargetLabel(job.target, botNames)}</Badge>
              {job.status === 'active' && job.pending_coalesce ? (
                <Badge tone="warn">空闲后补发</Badge>
              ) : null}
            </div>

            <div className="flex flex-wrap items-center gap-1.5">
              {isLive ? (
                <Button
                  size="sm"
                  variant="primary"
                  disabled={busy}
                  onClick={() => void handleRunNow()}
                >
                  <PlayIcon className="h-3 w-3" />
                  <span>立即执行</span>
                </Button>
              ) : null}
              {isLive && !isManaged ? (
                <>
                  <Button
                    size="sm"
                    variant="soft"
                    disabled={busy}
                    onClick={() => void handleTogglePause()}
                  >
                    {job.status === 'active' ? (
                      <>
                        <PauseIcon className="h-3 w-3" />
                        <span>暂停</span>
                      </>
                    ) : (
                      <>
                        <PlayIcon className="h-3 w-3" />
                        <span>恢复</span>
                      </>
                    )}
                  </Button>
                  <Button
                    size="sm"
                    variant="soft"
                    onClick={() => {
                      onClose();
                      onEditJob(job);
                    }}
                  >
                    <EditIcon className="h-3.5 w-3.5" />
                    <span>编辑</span>
                  </Button>
                </>
              ) : null}
            </div>
          </div>

          {/* Upcoming Fires (rendered in user's local clock) */}
          {data.upcoming_fires.length > 0 ? (
            <div className="space-y-2">
              <div className="flex items-center justify-between text-xs font-medium text-secondary">
                <span>后续触发时间</span>
                {job.next_fire_in_secs !== null && job.next_fire_in_secs !== undefined ? (
                  <span className="font-mono text-2xs text-muted tabular-nums">
                    {formatCountdown(job.next_fire_in_secs)}
                  </span>
                ) : null}
              </div>
              <div className="homie-row-luminous divide-y divide-hairline overflow-hidden rounded-md">
                {data.upcoming_fires.map((fire) => (
                  <div
                    key={fire.effective_at_ms}
                    className="flex items-center justify-between gap-2 px-3.5 py-2 text-xs"
                  >
                    <span className="font-mono text-primary tabular-nums">
                      {formatLocalScheduleSlot(fire.effective_at_ms)}
                    </span>
                    {fire.quiet_deferred ? (
                      <Badge tone="warn" className="text-2xs">
                        <DreamIcon className="h-3 w-3" />
                        <span>勿扰顺延</span>
                      </Badge>
                    ) : null}
                  </div>
                ))}
              </div>
            </div>
          ) : null}

          {/* Target Instruction / Signal Payload */}
          <div className="space-y-1.5">
            <span className="block text-xs font-medium text-secondary">
              {job.target.kind === 'signal' ? '信号载荷' : '执行内容'}
            </span>
            {job.target.kind === 'signal' ? (
              <pre className="homie-scroll max-h-40 overflow-auto rounded-md bg-wash p-3 font-mono text-2xs text-primary">
                {`scheduler.tick.${job.target.slug}\n${JSON.stringify(job.target.data ?? {}, null, 2)}`}
              </pre>
            ) : isHeartbeat ? (
              <div className="space-y-2 rounded-md bg-wash px-3.5 py-2.5">
                <button
                  type="button"
                  onClick={() => setShowSystemPrompt((v) => !v)}
                  className="inline-flex cursor-pointer items-center gap-1.5 text-xs text-secondary outline-none transition-colors hover:text-primary"
                >
                  {showSystemPrompt ? (
                    <CaretDownIcon className="h-3.5 w-3.5 text-muted" />
                  ) : (
                    <CaretRightIcon className="h-3.5 w-3.5 text-muted" />
                  )}
                  <span>默认指令</span>
                </button>
                {showSystemPrompt ? (
                  <pre className="homie-scroll max-h-48 overflow-auto rounded-sm bg-elevated p-2.5 font-mono text-2xs leading-relaxed whitespace-pre-wrap text-secondary">
                    {job.target.prompt}
                  </pre>
                ) : null}
              </div>
            ) : (
              <p className="rounded-md bg-wash px-3.5 py-2.5 text-xs leading-relaxed whitespace-pre-wrap text-primary">
                {job.target.prompt}
              </p>
            )}
          </div>

          {/* Governance Metadata */}
          <div className="grid grid-cols-2 gap-2 text-2xs">
            <div className="rounded-md bg-wash px-3 py-2">
              <span className="block text-muted">优先级 / 重叠</span>
              <span className="mt-0.5 block text-primary">
                {PRIORITY_LABELS[job.priority]} · {OVERLAP_POLICY_LABELS[job.overlap_policy]}
              </span>
            </div>
            <div className="rounded-md bg-wash px-3 py-2">
              <span className="block text-muted">漏跑 / 勿扰</span>
              <span className="mt-0.5 block text-primary">
                {MISFIRE_POLICY_LABELS[job.misfire_policy]}
                {job.quiet_policy ? ` · ${QUIET_POLICY_LABELS[job.quiet_policy]}` : ''}
              </span>
            </div>
            <div className="rounded-md bg-wash px-3 py-2">
              <span className="block text-muted">累计执行</span>
              <span className="mt-0.5 block font-mono text-primary tabular-nums">
                {job.run_count} 次{job.max_runs ? ` / 上限 ${job.max_runs}` : ''}
              </span>
            </div>
            <div className="rounded-md bg-wash px-3 py-2">
              <span className="block text-muted">上次触发</span>
              <span className="mt-0.5 block font-mono text-primary">
                {job.last_fired_at_ms ? formatDateTime(job.last_fired_at_ms) : '尚未执行'}
              </span>
            </div>
          </div>

          {/* Recent Runs */}
          <div className="space-y-2">
            <span className="block text-xs font-medium text-secondary">最近运行</span>
            {data.recent_runs.length === 0 ? (
              <p className="rounded-md bg-wash px-3.5 py-3 text-2xs text-muted">暂无执行记录</p>
            ) : (
              <div className="homie-row-luminous divide-y divide-hairline overflow-hidden rounded-md">
                {data.recent_runs.map((run) => {
                  const meta = RUN_OUTCOME_META[run.outcome];
                  return (
                    <div key={run.run_id} className="space-y-1 px-3.5 py-2.5 text-xs">
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex items-center gap-2">
                          <StatusDot tone={meta.dotTone} tooltip={meta.label} />
                          <span className="font-medium text-primary">{meta.label}</span>
                          <span className="text-2xs text-muted">
                            {FIRED_REASON_LABELS[run.fired_reason]}
                          </span>
                        </div>
                        <span className="font-mono text-2xs text-muted tabular-nums">
                          {formatRelativeTime(run.fired_at_ms)}
                        </span>
                      </div>
                      {run.error_message ? (
                        <p className="text-2xs text-err">{run.error_message}</p>
                      ) : null}
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </div>
      )}
    </Dialog>
  );
}
