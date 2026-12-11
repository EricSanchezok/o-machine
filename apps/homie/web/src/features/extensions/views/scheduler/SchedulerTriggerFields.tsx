import { cn } from '@/design/cn';
import { DreamIcon, SchedulerIcon } from '@/design/icons';
import { FilterChips, Input, SegmentedTabs, Select, Switch } from '@/design/primitives';
import {
  type ConditionMode,
  type CronPreset,
  type EveryUnit,
  type JobDraft,
  nextMorningNineMs,
  type TriggerMode,
  toDatetimeLocalValue,
} from '@/features/extensions/views/scheduler/jobDraft';
import {
  formatLocalScheduleSlot,
  type JobPreviewResponse,
} from '@/features/extensions/views/scheduler/types';

export interface SchedulerTriggerFieldsProps {
  draft: JobDraft;
  onPatch: (patch: Partial<JobDraft>) => void;
  defaultTimezone?: string;
  preview: JobPreviewResponse | null;
  previewError: string | null;
  previewing: boolean;
}

const TRIGGER_MODE_OPTIONS: readonly { value: TriggerMode; label: string }[] = [
  { value: 'cron', label: '周期' },
  { value: 'at', label: '一次性' },
  { value: 'every', label: '间隔' },
  { value: 'condition', label: '条件' },
];

const CRON_PRESET_OPTIONS: readonly { value: CronPreset; label: string }[] = [
  { value: 'daily', label: '每天' },
  { value: 'weekdays', label: '工作日' },
  { value: 'weekly', label: '每周' },
  { value: 'custom', label: '自定义 Cron' },
];

const CONDITION_MODE_OPTIONS: readonly { value: ConditionMode; label: string }[] = [
  { value: 'idle', label: '空闲触发' },
  { value: 'signal', label: '信号触发' },
];

const WEEKDAY_OPTIONS = [
  { value: '1', label: '每周一' },
  { value: '2', label: '每周二' },
  { value: '3', label: '每周三' },
  { value: '4', label: '每周四' },
  { value: '5', label: '每周五' },
  { value: '6', label: '每周六' },
  { value: '0', label: '每周日' },
] as const;

const EVERY_UNIT_OPTIONS: readonly { value: EveryUnit; label: string }[] = [
  { value: 'm', label: '分钟' },
  { value: 'h', label: '小时' },
  { value: 'd', label: '天' },
];

export function SchedulerTriggerFields({
  draft,
  onPatch,
  defaultTimezone,
  preview,
  previewError,
  previewing,
}: SchedulerTriggerFieldsProps) {
  return (
    <div className="space-y-2.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs font-medium text-secondary">触发方式</span>
        <SegmentedTabs
          value={draft.triggerMode}
          onValueChange={(triggerMode) => onPatch({ triggerMode, quickAfterSecs: null })}
          options={TRIGGER_MODE_OPTIONS}
        />
      </div>

      {draft.triggerMode === 'cron' ? (
        <div className="space-y-2.5 rounded-md bg-wash p-3">
          <FilterChips
            size="xs"
            value={draft.cronPreset}
            onValueChange={(cronPreset) => onPatch({ cronPreset })}
            options={CRON_PRESET_OPTIONS}
          />

          {draft.cronPreset === 'custom' ? (
            <Input
              value={draft.customCron}
              onChange={(ev) => onPatch({ customCron: ev.target.value })}
              placeholder="分 时 日 月 周（例如 0 9,21 * * *）"
              className="font-mono text-xs"
            />
          ) : (
            <div className="flex items-center gap-2">
              {draft.cronPreset === 'weekly' ? (
                <Select
                  value={draft.cronDow}
                  onValueChange={(cronDow) => onPatch({ cronDow })}
                  label="星期几"
                  className="w-28 shrink-0"
                  options={WEEKDAY_OPTIONS}
                />
              ) : null}
              <Input
                type="time"
                value={draft.cronTime}
                onChange={(ev) => onPatch({ cronTime: ev.target.value })}
                aria-label="触发时间"
                className="w-32 font-mono text-xs"
              />
              <Input
                value={draft.cronTz}
                onChange={(ev) => onPatch({ cronTz: ev.target.value })}
                placeholder={defaultTimezone ? `默认 ${defaultTimezone}` : '默认主机时区'}
                aria-label="时区"
                className="min-w-0 flex-1 font-mono text-xs"
              />
            </div>
          )}
        </div>
      ) : null}

      {draft.triggerMode === 'at' ? (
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
                onClick={() => onPatch({ quickAfterSecs: secs })}
                className={cn(
                  'cursor-pointer rounded-pill px-2.5 py-1 text-xs font-medium transition-colors outline-none',
                  draft.quickAfterSecs === secs
                    ? 'homie-tactile-accent text-accent-fg'
                    : 'bg-elevated text-secondary hover:bg-wash-hover hover:text-primary',
                )}
              >
                {label}
              </button>
            ))}
            <button
              type="button"
              onClick={() =>
                onPatch({
                  quickAfterSecs: null,
                  atLocal: toDatetimeLocalValue(nextMorningNineMs()),
                })
              }
              className="cursor-pointer rounded-pill bg-elevated px-2.5 py-1 text-xs font-medium text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
            >
              明早 09:00
            </button>
          </div>
          <Input
            type="datetime-local"
            value={draft.atLocal}
            onChange={(ev) => onPatch({ quickAfterSecs: null, atLocal: ev.target.value })}
            aria-label="指定时间"
            className="font-mono text-xs"
          />
        </div>
      ) : null}

      {draft.triggerMode === 'every' ? (
        <div className="flex items-center gap-2 rounded-md bg-wash p-3">
          <span className="text-xs text-secondary">每隔</span>
          <Input
            value={draft.everyAmount}
            onChange={(ev) => onPatch({ everyAmount: ev.target.value.replace(/[^0-9]/g, '') })}
            aria-label="间隔数值"
            className="w-20 font-mono text-xs"
          />
          <Select
            value={draft.everyUnit}
            onValueChange={(everyUnit) => onPatch({ everyUnit })}
            label="间隔单位"
            className="w-24"
            options={EVERY_UNIT_OPTIONS}
          />
        </div>
      ) : null}

      {draft.triggerMode === 'condition' ? (
        <div className="space-y-2.5 rounded-md bg-wash p-3">
          <FilterChips
            size="xs"
            value={draft.conditionMode}
            onValueChange={(conditionMode) => onPatch({ conditionMode })}
            options={CONDITION_MODE_OPTIONS}
          />

          {draft.conditionMode === 'idle' ? (
            <div className="flex items-center gap-2 text-xs text-secondary">
              <span>离开</span>
              <Input
                value={draft.idleMins}
                onChange={(ev) => onPatch({ idleMins: ev.target.value.replace(/[^0-9]/g, '') })}
                aria-label="空闲分钟数"
                className="w-20 font-mono text-xs"
              />
              <span>分钟后触发</span>
            </div>
          ) : (
            <div className="space-y-2">
              <Input
                value={draft.signalPattern}
                onChange={(ev) => onPatch({ signalPattern: ev.target.value })}
                placeholder="信号模式（例如 workspace.* 或 memory.dream.completed）"
                className="font-mono text-xs"
              />
              <div className="flex items-center justify-between gap-2 text-xs text-secondary">
                <div className="flex items-center gap-2">
                  <span>仅触发一次</span>
                  <Switch
                    checked={draft.signalOneShot}
                    onCheckedChange={(signalOneShot) => onPatch({ signalOneShot })}
                    label="信号仅触发一次"
                  />
                </div>
                {draft.signalOneShot ? (
                  <Input
                    value={draft.signalTimeoutMins}
                    onChange={(ev) =>
                      onPatch({ signalTimeoutMins: ev.target.value.replace(/[^0-9]/g, '') })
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
              className="inline-flex items-center gap-1 rounded-pill bg-floating px-2 py-0.5 font-mono text-primary tabular-nums"
            >
              <span>{formatLocalScheduleSlot(fire.effective_at_ms)}</span>
              {fire.quiet_deferred ? (
                <DreamIcon className="h-3 w-3 text-warn" aria-label="勿扰顺延" />
              ) : null}
            </span>
          ))}
        </div>
      ) : null}
    </div>
  );
}
