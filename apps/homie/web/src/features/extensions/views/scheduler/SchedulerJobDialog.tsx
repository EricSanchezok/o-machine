import { type FormEvent, useEffect, useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { CaretDownIcon, CaretRightIcon, DreamIcon, SchedulerIcon } from '@/design/icons';
import { Badge, Button, Dialog, Input, SegmentedTabs, Select, Switch } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  formatLocalScheduleSlot,
  type JobCreateResponse,
  type JobPreviewResponse,
  type JobRecord,
  type JobUpdateResponse,
  MISFIRE_POLICY_LABELS,
  type MisfirePolicy,
  OVERLAP_POLICY_LABELS,
  type OverlapPolicy,
  PRIORITY_LABELS,
  type Priority,
  QUIET_POLICY_LABELS,
  type QuietPolicy,
  TARGET_KIND_LABELS,
  type TargetSpec,
  type TriggerInput,
} from '@/features/extensions/views/scheduler/types';

export interface SchedulerJobDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string | null;
  defaultTimezone?: string;
  editingJob?: JobRecord | null;
  onSaved: () => void;
}

type TriggerMode = 'cron' | 'at' | 'every' | 'condition';
type CronPreset = 'daily' | 'weekdays' | 'weekly' | 'custom';
type EveryUnit = 'm' | 'h' | 'd';
type ConditionMode = 'idle' | 'signal';
type TargetKind = 'foreground' | 'bot' | 'ephemeral_bot' | 'signal';

function toDatetimeLocalValue(ms: number): string {
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function nextMorningNineMs(): number {
  const d = new Date();
  d.setDate(d.getDate() + 1);
  d.setHours(9, 0, 0, 0);
  return d.getTime();
}

function buildCronExpr(preset: CronPreset, hhmm: string, dow: string, customExpr: string): string {
  if (preset === 'custom') return customExpr.trim();
  const [hStr, mStr] = hhmm.split(':');
  const hour = Number.parseInt(hStr ?? '9', 10);
  const minute = Number.parseInt(mStr ?? '0', 10);
  const m = Number.isFinite(minute) ? minute : 0;
  const h = Number.isFinite(hour) ? hour : 9;
  if (preset === 'daily') return `${m} ${h} * * *`;
  if (preset === 'weekdays') return `${m} ${h} * * 1-5`;
  return `${m} ${h} * * ${dow}`;
}

function parseCronToDraft(expr: string): {
  preset: CronPreset;
  hhmm: string;
  dow: string;
  custom: string;
} {
  const parts = expr.trim().split(/\s+/);
  if (parts.length === 5 && parts[2] === '*' && parts[3] === '*') {
    const [m, h, , , dow] = parts;
    if (m && h && /^\d+$/.test(m) && /^\d+$/.test(h)) {
      const hhmm = `${h.padStart(2, '0')}:${m.padStart(2, '0')}`;
      if (dow === '*') return { preset: 'daily', hhmm, dow: '1', custom: expr };
      if (dow === '1-5') return { preset: 'weekdays', hhmm, dow: '1', custom: expr };
      if (dow && /^[0-7]$/.test(dow)) {
        return { preset: 'weekly', hhmm, dow: dow === '7' ? '0' : dow, custom: expr };
      }
    }
  }
  return { preset: 'custom', hhmm: '09:00', dow: '1', custom: expr };
}

/**
 * Create & Edit Scheduled Job modal with preset-driven trigger controls, live debounced
 * `scheduler.job.preview` validation, and progressive-disclosure advanced governance policies.
 */
export function SchedulerJobDialog({
  open,
  onOpenChange,
  namespace,
  defaultTimezone,
  editingJob = null,
  onSaved,
}: SchedulerJobDialogProps) {
  const bots = useHomieStore((s) => s.bots.bots);
  const isEditing = editingJob !== null;

  const [title, setTitle] = useState('');
  const [triggerMode, setTriggerMode] = useState<TriggerMode>('cron');

  // Cron fields
  const [cronPreset, setCronPreset] = useState<CronPreset>('daily');
  const [cronTime, setCronTime] = useState('09:00');
  const [cronDow, setCronDow] = useState('1');
  const [customCron, setCustomCron] = useState('0 9 * * *');
  const [cronTz, setCronTz] = useState('');

  // One-shot fields
  const [atLocal, setAtLocal] = useState('');
  const [quickAfterSecs, setQuickAfterSecs] = useState<number | null>(null);

  // Interval fields
  const [everyAmount, setEveryAmount] = useState('2');
  const [everyUnit, setEveryUnit] = useState<EveryUnit>('h');

  // Condition fields (idle / signal)
  const [conditionMode, setConditionMode] = useState<ConditionMode>('idle');
  const [idleMins, setIdleMins] = useState('15');
  const [signalPattern, setSignalPattern] = useState('');
  const [signalOneShot, setSignalOneShot] = useState(true);
  const [signalTimeoutMins, setSignalTimeoutMins] = useState('');

  // Target fields
  const [targetKind, setTargetKind] = useState<TargetKind>('foreground');
  const [prompt, setPrompt] = useState('');
  const [botId, setBotId] = useState('');
  const [ephemeralName, setEphemeralName] = useState('');
  const [ephemeralRole, setEphemeralRole] = useState('');
  const [signalSlug, setSignalSlug] = useState('');
  const [signalDataText, setSignalDataText] = useState('');

  // Advanced policies
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [priority, setPriority] = useState<Priority>('normal');
  const [quietPolicy, setQuietPolicy] = useState<QuietPolicy>('defer');
  const [overlapPolicy, setOverlapPolicy] = useState<OverlapPolicy>('skip');
  const [misfirePolicy, setMisfirePolicy] = useState<MisfirePolicy>('skip_stale');
  const [tagsText, setTagsText] = useState('');
  const [maxRunsText, setMaxRunsText] = useState('');

  // Live preview & submit
  const [preview, setPreview] = useState<JobPreviewResponse | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [previewing, setPreviewing] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (!open) return;
    setPreview(null);
    setPreviewError(null);
    setShowAdvanced(false);

    if (editingJob) {
      setTitle(editingJob.title);
      setPriority(editingJob.priority);
      setQuietPolicy(editingJob.quiet_policy ?? 'defer');
      setOverlapPolicy(editingJob.overlap_policy);
      setMisfirePolicy(editingJob.misfire_policy);
      setTagsText((editingJob.tags ?? []).join(', '));
      setMaxRunsText(editingJob.max_runs ? String(editingJob.max_runs) : '');

      const t = editingJob.trigger;
      if (t.kind === 'cron') {
        setTriggerMode('cron');
        const parsed = parseCronToDraft(t.expr);
        setCronPreset(parsed.preset);
        setCronTime(parsed.hhmm);
        setCronDow(parsed.dow);
        setCustomCron(parsed.custom);
        setCronTz(t.tz);
      } else if (t.kind === 'at') {
        setTriggerMode('at');
        setQuickAfterSecs(null);
        setAtLocal(toDatetimeLocalValue(t.at_ms));
      } else if (t.kind === 'every') {
        setTriggerMode('every');
        if (t.interval_secs % 86400 === 0) {
          setEveryAmount(String(t.interval_secs / 86400));
          setEveryUnit('d');
        } else if (t.interval_secs % 3600 === 0) {
          setEveryAmount(String(t.interval_secs / 3600));
          setEveryUnit('h');
        } else {
          setEveryAmount(String(Math.max(1, Math.round(t.interval_secs / 60))));
          setEveryUnit('m');
        }
      } else if (t.kind === 'idle') {
        setTriggerMode('condition');
        setConditionMode('idle');
        setIdleMins(String(Math.max(1, Math.round(t.idle_secs / 60))));
      } else {
        setTriggerMode('condition');
        setConditionMode('signal');
        setSignalPattern(t.pattern);
        setSignalOneShot(t.one_shot);
        setSignalTimeoutMins('');
      }

      const tgt = editingJob.target;
      setTargetKind(tgt.kind);
      if (tgt.kind === 'foreground') {
        setPrompt(tgt.prompt);
      } else if (tgt.kind === 'bot') {
        setBotId(tgt.bot_id);
        setPrompt(tgt.prompt);
      } else if (tgt.kind === 'ephemeral_bot') {
        setEphemeralName(tgt.name);
        setEphemeralRole(tgt.role);
        setPrompt(tgt.prompt);
      } else {
        setSignalSlug(tgt.slug);
        setSignalDataText(tgt.data !== undefined ? JSON.stringify(tgt.data, null, 2) : '');
      }
      return;
    }

    // Fresh defaults
    setTitle('');
    setTriggerMode('cron');
    setCronPreset('daily');
    setCronTime('09:00');
    setCronDow('1');
    setCustomCron('0 9 * * *');
    setCronTz('');
    setQuickAfterSecs(null);
    setAtLocal(toDatetimeLocalValue(Date.now() + 30 * 60 * 1000));
    setEveryAmount('2');
    setEveryUnit('h');
    setConditionMode('idle');
    setIdleMins('15');
    setSignalPattern('');
    setSignalOneShot(true);
    setSignalTimeoutMins('');
    setTargetKind('foreground');
    setPrompt('');
    setBotId(bots[0]?.id ?? '');
    setEphemeralName('');
    setEphemeralRole('');
    setSignalSlug('');
    setSignalDataText('');
    setPriority('normal');
    setQuietPolicy('defer');
    setOverlapPolicy('skip');
    setMisfirePolicy('skip_stale');
    setTagsText('');
    setMaxRunsText('');
  }, [bots, editingJob, open]);

  const candidateTrigger = useMemo<TriggerInput | null>(() => {
    if (triggerMode === 'cron') {
      const expr = buildCronExpr(cronPreset, cronTime, cronDow, customCron);
      if (!expr) return null;
      return cronTz.trim() ? { kind: 'cron', expr, tz: cronTz.trim() } : { kind: 'cron', expr };
    }
    if (triggerMode === 'at') {
      if (quickAfterSecs !== null) {
        return { kind: 'at', after_secs: quickAfterSecs };
      }
      if (!atLocal) return null;
      const parsed = Date.parse(atLocal);
      if (Number.isNaN(parsed)) return null;
      return { kind: 'at', at: new Date(parsed).toISOString() };
    }
    if (triggerMode === 'every') {
      const amount = Number.parseInt(everyAmount, 10);
      if (!Number.isFinite(amount) || amount <= 0) return null;
      const mult = everyUnit === 'd' ? 86400 : everyUnit === 'h' ? 3600 : 60;
      return { kind: 'every', interval_secs: amount * mult };
    }
    if (conditionMode === 'idle') {
      const mins = Number.parseInt(idleMins, 10);
      if (!Number.isFinite(mins) || mins <= 0) return null;
      return { kind: 'idle', idle_secs: mins * 60 };
    }
    const pat = signalPattern.trim();
    if (!pat) return null;
    const out: TriggerInput = { kind: 'signal', pattern: pat, one_shot: signalOneShot };
    const timeoutM = Number.parseInt(signalTimeoutMins, 10);
    if (signalOneShot && Number.isFinite(timeoutM) && timeoutM > 0) {
      out.timeout_secs = timeoutM * 60;
    }
    return out;
  }, [
    atLocal,
    conditionMode,
    cronDow,
    cronPreset,
    cronTime,
    cronTz,
    customCron,
    everyAmount,
    everyUnit,
    idleMins,
    quickAfterSecs,
    signalOneShot,
    signalPattern,
    signalTimeoutMins,
    triggerMode,
  ]);

  // Live backend schedule preview (`scheduler.job.preview`)
  useEffect(() => {
    if (!open || !namespace || !candidateTrigger) {
      setPreview(null);
      setPreviewError(null);
      return;
    }
    let cancelled = false;
    const timer = window.setTimeout(() => {
      setPreviewing(true);
      const req: Record<string, unknown> = {
        trigger: candidateTrigger,
        target_kind: targetKind,
        count: 3,
      };
      if (targetKind === 'foreground') {
        req.quiet_policy = quietPolicy;
      }
      void callExtensionJson<JobPreviewResponse>(namespace, 'job.preview', req)
        .then((res) => {
          if (!cancelled) {
            setPreview(res);
            setPreviewError(null);
          }
        })
        .catch((err) => {
          if (!cancelled) {
            setPreview(null);
            setPreviewError(formatBridgeError(err));
          }
        })
        .finally(() => {
          if (!cancelled) setPreviewing(false);
        });
    }, 280);

    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [candidateTrigger, namespace, open, quietPolicy, targetKind]);

  const targetReady =
    targetKind === 'foreground'
      ? prompt.trim().length > 0
      : targetKind === 'bot'
        ? botId.trim().length > 0 && prompt.trim().length > 0
        : targetKind === 'ephemeral_bot'
          ? ephemeralName.trim().length > 0 &&
            ephemeralRole.trim().length > 0 &&
            prompt.trim().length > 0
          : signalSlug.trim().length > 0;

  const canSubmit =
    Boolean(namespace) &&
    title.trim().length > 0 &&
    candidateTrigger !== null &&
    !previewError &&
    targetReady &&
    !submitting;

  async function handleSubmit(ev?: FormEvent) {
    ev?.preventDefault();
    if (!namespace || !canSubmit || !candidateTrigger) return;

    let parsedSignalData: unknown = {};
    if (targetKind === 'signal' && signalDataText.trim()) {
      try {
        parsedSignalData = JSON.parse(signalDataText);
      } catch {
        toast.error('信号数据不是合法 JSON');
        return;
      }
    }

    const tags = tagsText
      .split(/[,，]/u)
      .map((t) => t.trim())
      .filter(Boolean);
    const maxRunsNum = Number.parseInt(maxRunsText.trim(), 10);
    const maxRuns = Number.isFinite(maxRunsNum) && maxRunsNum > 0 ? maxRunsNum : null;

    setSubmitting(true);
    try {
      if (editingJob) {
        const updatePayload: Record<string, unknown> = {
          job_id: editingJob.id,
          title: title.trim(),
          trigger: candidateTrigger,
          priority,
          overlap_policy: overlapPolicy,
          misfire_policy: misfirePolicy,
          tags,
          max_runs: maxRuns,
        };
        if (editingJob.target.kind === 'foreground') {
          updatePayload.quiet_policy = quietPolicy;
        }
        if (editingJob.target.kind === 'signal') {
          updatePayload.data = parsedSignalData;
        } else {
          updatePayload.prompt = prompt.trim();
        }
        await callExtensionJson<JobUpdateResponse>(namespace, 'job.update', updatePayload);
        toast.success(`已更新 ${title.trim()}`);
      } else {
        let target: TargetSpec;
        if (targetKind === 'foreground') {
          target = { kind: 'foreground', prompt: prompt.trim() };
        } else if (targetKind === 'bot') {
          target = { kind: 'bot', bot_id: botId.trim(), prompt: prompt.trim() };
        } else if (targetKind === 'ephemeral_bot') {
          target = {
            kind: 'ephemeral_bot',
            name: ephemeralName.trim(),
            role: ephemeralRole.trim(),
            prompt: prompt.trim(),
          };
        } else {
          target = { kind: 'signal', slug: signalSlug.trim(), data: parsedSignalData };
        }

        const createPayload: Record<string, unknown> = {
          title: title.trim(),
          trigger: candidateTrigger,
          target,
          priority,
          overlap_policy: overlapPolicy,
          misfire_policy: misfirePolicy,
          tags,
        };
        if (targetKind === 'foreground') createPayload.quiet_policy = quietPolicy;
        if (maxRuns !== null) createPayload.max_runs = maxRuns;

        await callExtensionJson<JobCreateResponse>(namespace, 'job.create', createPayload);
        toast.success(`已创建 ${title.trim()}`);
      }
      onSaved();
      onOpenChange(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={isEditing ? '编辑定时任务' : '新建定时任务'}
      className="w-[min(540px,calc(100%-32px))]"
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button
            variant="primary"
            size="sm"
            disabled={!canSubmit}
            onClick={() => void handleSubmit()}
          >
            {submitting ? '保存中…' : isEditing ? '保存修改' : '创建'}
          </Button>
        </>
      }
    >
      <form onSubmit={(ev) => void handleSubmit(ev)} className="space-y-4">
        {/* 1. Title */}
        <div className="space-y-1.5">
          <label htmlFor="sched-title" className="block text-xs font-medium text-secondary">
            任务标题
          </label>
          <Input
            id="sched-title"
            value={title}
            onChange={(ev) => setTitle(ev.target.value)}
            placeholder="例如：每日晚间三行总结 / 每周一早间待办汇总"
            maxLength={120}
          />
        </div>

        {/* 2. Trigger Builder + Live Preview */}
        <div className="space-y-2.5">
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-secondary">触发方式</span>
            <SegmentedTabs
              value={triggerMode}
              onValueChange={(v) => {
                setTriggerMode(v);
                setQuickAfterSecs(null);
              }}
              options={[
                { value: 'cron', label: '周期' },
                { value: 'at', label: '一次性' },
                { value: 'every', label: '间隔' },
                { value: 'condition', label: '条件' },
              ]}
            />
          </div>

          {triggerMode === 'cron' ? (
            <div className="space-y-2.5 rounded-md bg-wash p-3">
              <div className="flex flex-wrap gap-1.5">
                {(
                  [
                    ['daily', '每天'],
                    ['weekdays', '工作日'],
                    ['weekly', '每周'],
                    ['custom', '自定义 Cron'],
                  ] as const
                ).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    onClick={() => setCronPreset(id)}
                    className={cn(
                      'cursor-pointer rounded-pill px-2.5 py-1 text-xs font-medium transition-colors outline-none',
                      cronPreset === id
                        ? 'homie-tactile-accent text-accent-fg'
                        : 'bg-surface text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    {label}
                  </button>
                ))}
              </div>

              {cronPreset === 'custom' ? (
                <Input
                  value={customCron}
                  onChange={(ev) => setCustomCron(ev.target.value)}
                  placeholder="分 时 日 月 周（例如 0 9,21 * * *）"
                  className="font-mono text-xs"
                />
              ) : (
                <div className="flex items-center gap-2">
                  {cronPreset === 'weekly' ? (
                    <Select
                      value={cronDow}
                      onValueChange={setCronDow}
                      ariaLabel="星期几"
                      className="w-28 shrink-0"
                      options={[
                        { value: '1', label: '每周一' },
                        { value: '2', label: '每周二' },
                        { value: '3', label: '每周三' },
                        { value: '4', label: '每周四' },
                        { value: '5', label: '每周五' },
                        { value: '6', label: '每周六' },
                        { value: '0', label: '每周日' },
                      ]}
                    />
                  ) : null}
                  <Input
                    type="time"
                    value={cronTime}
                    onChange={(ev) => setCronTime(ev.target.value)}
                    aria-label="触发时间"
                    className="w-32 font-mono text-xs"
                  />
                  <Input
                    value={cronTz}
                    onChange={(ev) => setCronTz(ev.target.value)}
                    placeholder={defaultTimezone ? `默认 ${defaultTimezone}` : '默认主机时区'}
                    aria-label="时区"
                    className="min-w-0 flex-1 font-mono text-xs"
                  />
                </div>
              )}
            </div>
          ) : null}

          {triggerMode === 'at' ? (
            <div className="space-y-2.5 rounded-md bg-wash p-3">
              <div className="flex flex-wrap gap-1.5">
                {(
                  [
                    [900, '15 分钟后'],
                    [1800, '30 分钟后'],
                    [3600, '1 小时后'],
                  ] as const
                ).map(([secs, label]) => (
                  <button
                    key={secs}
                    type="button"
                    onClick={() => setQuickAfterSecs(secs)}
                    className={cn(
                      'cursor-pointer rounded-pill px-2.5 py-1 text-xs font-medium transition-colors outline-none',
                      quickAfterSecs === secs
                        ? 'homie-tactile-accent text-accent-fg'
                        : 'bg-surface text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    {label}
                  </button>
                ))}
                <button
                  type="button"
                  onClick={() => {
                    setQuickAfterSecs(null);
                    setAtLocal(toDatetimeLocalValue(nextMorningNineMs()));
                  }}
                  className="cursor-pointer rounded-pill bg-surface px-2.5 py-1 text-xs font-medium text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                >
                  明早 09:00
                </button>
              </div>
              <Input
                type="datetime-local"
                value={atLocal}
                onChange={(ev) => {
                  setQuickAfterSecs(null);
                  setAtLocal(ev.target.value);
                }}
                aria-label="指定时间"
                className="font-mono text-xs"
              />
            </div>
          ) : null}

          {triggerMode === 'every' ? (
            <div className="flex items-center gap-2 rounded-md bg-wash p-3">
              <span className="text-xs text-secondary">每隔</span>
              <Input
                value={everyAmount}
                onChange={(ev) => setEveryAmount(ev.target.value.replace(/[^0-9]/g, ''))}
                aria-label="间隔数值"
                className="w-20 font-mono text-xs"
              />
              <Select
                value={everyUnit}
                onValueChange={setEveryUnit}
                ariaLabel="间隔单位"
                className="w-24"
                options={[
                  { value: 'm', label: '分钟' },
                  { value: 'h', label: '小时' },
                  { value: 'd', label: '天' },
                ]}
              />
            </div>
          ) : null}

          {triggerMode === 'condition' ? (
            <div className="space-y-2.5 rounded-md bg-wash p-3">
              <div className="flex gap-1.5">
                {(
                  [
                    ['idle', '空闲触发'],
                    ['signal', '信号触发'],
                  ] as const
                ).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    onClick={() => setConditionMode(id)}
                    className={cn(
                      'cursor-pointer rounded-pill px-2.5 py-1 text-xs font-medium transition-colors outline-none',
                      conditionMode === id
                        ? 'homie-tactile-accent text-accent-fg'
                        : 'bg-surface text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    {label}
                  </button>
                ))}
              </div>

              {conditionMode === 'idle' ? (
                <div className="flex items-center gap-2 text-xs text-secondary">
                  <span>离开</span>
                  <Input
                    value={idleMins}
                    onChange={(ev) => setIdleMins(ev.target.value.replace(/[^0-9]/g, ''))}
                    aria-label="空闲分钟数"
                    className="w-20 font-mono text-xs"
                  />
                  <span>分钟后触发</span>
                </div>
              ) : (
                <div className="space-y-2">
                  <Input
                    value={signalPattern}
                    onChange={(ev) => setSignalPattern(ev.target.value)}
                    placeholder="信号模式（例如 workspace.* 或 memory.dream.completed）"
                    className="font-mono text-xs"
                  />
                  <div className="flex items-center justify-between gap-2 text-xs text-secondary">
                    <div className="flex items-center gap-2">
                      <span>仅触发一次</span>
                      <Switch
                        checked={signalOneShot}
                        onCheckedChange={setSignalOneShot}
                        label="信号仅触发一次"
                      />
                    </div>
                    {signalOneShot ? (
                      <Input
                        value={signalTimeoutMins}
                        onChange={(ev) =>
                          setSignalTimeoutMins(ev.target.value.replace(/[^0-9]/g, ''))
                        }
                        placeholder="超时兜底 (分钟)"
                        className="w-36 font-mono text-xs"
                      />
                    ) : null}
                  </div>
                </div>
              )}
            </div>
          ) : null}

          {/* Live Backend Preview Bar */}
          {previewError ? (
            <p className="rounded-sm bg-err-wash px-3 py-1.5 text-2xs text-err">{previewError}</p>
          ) : preview && preview.upcoming_fires.length > 0 ? (
            <div className="flex flex-wrap items-center gap-1.5 rounded-sm bg-wash px-3 py-2 text-2xs text-secondary">
              <SchedulerIcon
                className={cn('h-3.5 w-3.5 shrink-0 text-muted', previewing && 'animate-pulse')}
              />
              <span className="text-muted">预计触发：</span>
              {preview.upcoming_fires.slice(0, 3).map((fire) => (
                <span
                  key={fire.effective_at_ms}
                  className="inline-flex items-center gap-1 rounded-pill bg-surface px-2 py-0.5 font-mono text-primary tabular-nums"
                >
                  <span>{formatLocalScheduleSlot(fire.effective_at_ms)}</span>
                  {fire.quiet_deferred ? (
                    <DreamIcon className="h-3 w-3 text-warn" aria-label="免打扰顺延" />
                  ) : null}
                </span>
              ))}
            </div>
          ) : null}
        </div>

        {/* 3. Target & Instruction */}
        <div className="space-y-2.5">
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-medium text-secondary">执行目标</span>
            {isEditing ? (
              <Badge tone="neutral" className="text-2xs">
                {TARGET_KIND_LABELS[targetKind] ?? targetKind}
              </Badge>
            ) : (
              <SegmentedTabs
                value={targetKind}
                onValueChange={setTargetKind}
                options={[
                  { value: 'foreground', label: '主脑' },
                  { value: 'bot', label: '分身' },
                  { value: 'ephemeral_bot', label: '临时分身' },
                  { value: 'signal', label: '信号' },
                ]}
              />
            )}
          </div>

          {targetKind === 'bot' && !isEditing ? (
            bots.length > 0 ? (
              <Select
                value={botId}
                onValueChange={setBotId}
                placeholder="选择常驻分身…"
                ariaLabel="目标分身"
                options={bots.map((b) => ({ value: b.id, label: b.name || b.id }))}
              />
            ) : (
              <Input
                value={botId}
                onChange={(ev) => setBotId(ev.target.value)}
                placeholder="输入分身 ID（例如 bot_...）"
                className="font-mono text-xs"
              />
            )
          ) : null}

          {targetKind === 'ephemeral_bot' && !isEditing ? (
            <div className="grid grid-cols-2 gap-2">
              <Input
                value={ephemeralName}
                onChange={(ev) => setEphemeralName(ev.target.value)}
                placeholder="临时分身名称（如 daily-digest）"
                className="font-mono text-xs"
              />
              <Input
                value={ephemeralRole}
                onChange={(ev) => setEphemeralRole(ev.target.value)}
                placeholder="一句话职责"
                className="text-xs"
              />
            </div>
          ) : null}

          {targetKind === 'signal' ? (
            <div className="space-y-2">
              {!isEditing ? (
                <div className="flex items-center gap-1.5">
                  <span className="shrink-0 font-mono text-xs text-muted">scheduler.tick.</span>
                  <Input
                    value={signalSlug}
                    onChange={(ev) => setSignalSlug(ev.target.value)}
                    placeholder="slug（小写字母/数字/下划线）"
                    className="min-w-0 flex-1 font-mono text-xs"
                  />
                </div>
              ) : null}
              <textarea
                rows={3}
                value={signalDataText}
                onChange={(ev) => setSignalDataText(ev.target.value)}
                placeholder='可选 JSON 载荷，例如 { "scope": "daily" }'
                spellCheck={false}
                className="w-full resize-none rounded-md bg-wash px-3.5 py-2.5 font-mono text-xs text-primary placeholder:text-muted outline-none transition-colors hover:bg-wash-hover"
              />
            </div>
          ) : (
            <textarea
              rows={3}
              value={prompt}
              onChange={(ev) => setPrompt(ev.target.value)}
              placeholder="到点后要执行的指令，例如：汇总今日未完成待办并简洁提醒我"
              className="w-full resize-none rounded-md bg-wash px-3.5 py-2.5 text-sm leading-relaxed text-primary placeholder:text-muted outline-none transition-colors hover:bg-wash-hover"
            />
          )}
        </div>

        {/* 4. Collapsed Advanced Governance Policies */}
        <div className="border-t border-hairline pt-2">
          <button
            type="button"
            onClick={() => setShowAdvanced((v) => !v)}
            className="flex cursor-pointer items-center gap-1.5 text-xs font-medium text-secondary outline-none transition-colors hover:text-primary"
          >
            {showAdvanced ? (
              <CaretDownIcon className="h-3.5 w-3.5" />
            ) : (
              <CaretRightIcon className="h-3.5 w-3.5" />
            )}
            <span>高级设置</span>
          </button>

          {showAdvanced ? (
            <div className="mt-3 space-y-3 rounded-md bg-wash p-3">
              <div className="grid grid-cols-2 gap-3">
                <div className="space-y-1">
                  <span className="block text-2xs font-medium text-secondary">优先级</span>
                  <Select
                    value={priority}
                    onValueChange={setPriority}
                    ariaLabel="优先级"
                    options={[
                      { value: 'low', label: PRIORITY_LABELS.low },
                      { value: 'normal', label: PRIORITY_LABELS.normal },
                      { value: 'high', label: PRIORITY_LABELS.high },
                      { value: 'urgent', label: PRIORITY_LABELS.urgent },
                    ]}
                  />
                </div>

                {targetKind === 'foreground' ? (
                  <div className="space-y-1">
                    <span className="block text-2xs font-medium text-secondary">免打扰策略</span>
                    <Select
                      value={quietPolicy}
                      onValueChange={setQuietPolicy}
                      ariaLabel="免打扰策略"
                      options={[
                        { value: 'defer', label: QUIET_POLICY_LABELS.defer },
                        { value: 'run_silent', label: QUIET_POLICY_LABELS.run_silent },
                        { value: 'bypass', label: QUIET_POLICY_LABELS.bypass },
                      ]}
                    />
                  </div>
                ) : (
                  <div className="space-y-1">
                    <span className="block text-2xs font-medium text-secondary">重叠策略</span>
                    <Select
                      value={overlapPolicy}
                      onValueChange={setOverlapPolicy}
                      ariaLabel="重叠策略"
                      options={[
                        { value: 'skip', label: OVERLAP_POLICY_LABELS.skip },
                        { value: 'coalesce', label: OVERLAP_POLICY_LABELS.coalesce },
                        { value: 'queue', label: OVERLAP_POLICY_LABELS.queue },
                      ]}
                    />
                  </div>
                )}
              </div>

              <div className="grid grid-cols-2 gap-3">
                {targetKind === 'foreground' ? (
                  <div className="space-y-1">
                    <span className="block text-2xs font-medium text-secondary">重叠策略</span>
                    <Select
                      value={overlapPolicy}
                      onValueChange={setOverlapPolicy}
                      ariaLabel="重叠策略"
                      options={[
                        { value: 'skip', label: OVERLAP_POLICY_LABELS.skip },
                        { value: 'coalesce', label: OVERLAP_POLICY_LABELS.coalesce },
                        { value: 'queue', label: OVERLAP_POLICY_LABELS.queue },
                      ]}
                    />
                  </div>
                ) : null}

                <div className="space-y-1">
                  <span className="block text-2xs font-medium text-secondary">离线漏跑策略</span>
                  <Select
                    value={misfirePolicy}
                    onValueChange={setMisfirePolicy}
                    ariaLabel="离线漏跑策略"
                    options={[
                      { value: 'skip_stale', label: MISFIRE_POLICY_LABELS.skip_stale },
                      { value: 'run_once', label: MISFIRE_POLICY_LABELS.run_once },
                      { value: 'skip_all', label: MISFIRE_POLICY_LABELS.skip_all },
                    ]}
                  />
                </div>
              </div>

              <div className="grid grid-cols-2 gap-3">
                <div className="space-y-1">
                  <label htmlFor="sched-tags" className="block text-2xs font-medium text-secondary">
                    标签（逗号分隔）
                  </label>
                  <Input
                    id="sched-tags"
                    value={tagsText}
                    onChange={(ev) => setTagsText(ev.target.value)}
                    placeholder="daily, review"
                    className="font-mono text-xs"
                  />
                </div>
                <div className="space-y-1">
                  <label
                    htmlFor="sched-max-runs"
                    className="block text-2xs font-medium text-secondary"
                  >
                    最大执行次数
                  </label>
                  <Input
                    id="sched-max-runs"
                    value={maxRunsText}
                    onChange={(ev) => setMaxRunsText(ev.target.value.replace(/[^0-9]/g, ''))}
                    placeholder="不限"
                    className="font-mono text-xs"
                  />
                </div>
              </div>
            </div>
          ) : null}
        </div>
      </form>
    </Dialog>
  );
}
