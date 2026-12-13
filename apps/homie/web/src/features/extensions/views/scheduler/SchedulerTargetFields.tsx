import type { BotSummary } from '@/bridge/generated';
import { Badge, Input, SegmentedTabs, Select, Textarea } from '@/design/primitives';
import type { JobDraft, TargetKind } from '@/features/extensions/views/scheduler/jobDraft';
import { TARGET_KIND_LABELS } from '@/features/extensions/views/scheduler/types';

export interface SchedulerTargetFieldsProps {
  draft: JobDraft;
  onPatch: (patch: Partial<JobDraft>) => void;
  isEditing: boolean;
  bots: readonly BotSummary[];
}

const TARGET_KIND_OPTIONS: readonly { value: TargetKind; label: string }[] = [
  { value: 'foreground', label: '主脑' },
  { value: 'bot', label: '分身' },
  { value: 'ephemeral_bot', label: '临时分身' },
  { value: 'signal', label: '信号' },
];

export function SchedulerTargetFields({
  draft,
  onPatch,
  isEditing,
  bots,
}: SchedulerTargetFieldsProps) {
  return (
    <div className="space-y-2.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs font-medium text-secondary">执行目标</span>
        {isEditing ? (
          <Badge tone="neutral" className="text-2xs">
            {TARGET_KIND_LABELS[draft.targetKind] ?? draft.targetKind}
          </Badge>
        ) : (
          <SegmentedTabs
            value={draft.targetKind}
            onValueChange={(targetKind) => onPatch({ targetKind })}
            options={TARGET_KIND_OPTIONS}
          />
        )}
      </div>

      {draft.targetKind === 'bot' && !isEditing ? (
        bots.length > 0 ? (
          <Select
            value={draft.botId}
            onValueChange={(botId) => onPatch({ botId })}
            placeholder="选择常驻分身…"
            label="目标分身"
            className="w-full"
            options={bots.map((b) => ({ value: b.id, label: b.name || b.id }))}
          />
        ) : (
          <Input
            value={draft.botId}
            onChange={(ev) => onPatch({ botId: ev.target.value })}
            placeholder="输入分身 ID（例如 bot_...）"
            className="font-mono text-xs"
          />
        )
      ) : null}

      {draft.targetKind === 'ephemeral_bot' && !isEditing ? (
        <div className="grid grid-cols-2 gap-2">
          <Input
            value={draft.ephemeralName}
            onChange={(ev) => onPatch({ ephemeralName: ev.target.value })}
            placeholder="临时分身名称（如 daily-digest）"
            className="font-mono text-xs"
          />
          <Input
            value={draft.ephemeralRole}
            onChange={(ev) => onPatch({ ephemeralRole: ev.target.value })}
            placeholder="一句话职责"
            className="text-xs"
          />
        </div>
      ) : null}

      {draft.targetKind === 'signal' ? (
        <div className="space-y-2">
          {!isEditing ? (
            <div className="flex items-center gap-1.5">
              <span className="shrink-0 font-mono text-xs text-muted">scheduler.tick.</span>
              <Input
                value={draft.signalSlug}
                onChange={(ev) => onPatch({ signalSlug: ev.target.value })}
                placeholder="任务标识（小写字母/数字/下划线）"
                className="min-w-0 flex-1 font-mono text-xs"
              />
            </div>
          ) : null}
          <Textarea
            rows={3}
            value={draft.signalDataText}
            onChange={(ev) => onPatch({ signalDataText: ev.target.value })}
            placeholder='可选 JSON 载荷，例如 { "scope": "daily" }'
            spellCheck={false}
            className="font-mono"
          />
        </div>
      ) : (
        <Textarea
          rows={3}
          value={draft.prompt}
          onChange={(ev) => onPatch({ prompt: ev.target.value })}
          placeholder="到点后要执行的指令，例如：汇总今日未完成待办并简洁提醒我"
          className="text-sm"
        />
      )}
    </div>
  );
}
