import { type FormEvent, useEffect, useMemo, useReducer, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { selectBots, useHomieStore } from '@/bridge/store';
import { CaretDownIcon, CaretRightIcon } from '@/design/icons';
import { Button, Dialog, Input, Select } from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  buildTriggerInput,
  createInitialJobDraft,
  type JobDraft,
  jobDraftReducer,
  TRIGGER_DRAFT_KEYS,
} from '@/features/extensions/views/scheduler/jobDraft';
import { SchedulerTargetFields } from '@/features/extensions/views/scheduler/SchedulerTargetFields';
import { SchedulerTriggerFields } from '@/features/extensions/views/scheduler/SchedulerTriggerFields';
import {
  type JobCreateResponse,
  type JobPreviewResponse,
  type JobRecord,
  type JobUpdateResponse,
  MISFIRE_POLICY_LABELS,
  OVERLAP_POLICY_LABELS,
  PRIORITY_LABELS,
  QUIET_POLICY_LABELS,
  type TargetSpec,
} from '@/features/extensions/views/scheduler/types';

export interface SchedulerJobDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string | null;
  defaultTimezone?: string;
  editingJob?: JobRecord | null;
  onSaved: () => void;
}

const PRIORITY_OPTIONS = [
  { value: 'low', label: PRIORITY_LABELS.low },
  { value: 'normal', label: PRIORITY_LABELS.normal },
  { value: 'high', label: PRIORITY_LABELS.high },
  { value: 'urgent', label: PRIORITY_LABELS.urgent },
] as const;

const QUIET_OPTIONS = [
  { value: 'defer', label: QUIET_POLICY_LABELS.defer },
  { value: 'run_silent', label: QUIET_POLICY_LABELS.run_silent },
  { value: 'bypass', label: QUIET_POLICY_LABELS.bypass },
] as const;

const OVERLAP_OPTIONS = [
  { value: 'skip', label: OVERLAP_POLICY_LABELS.skip },
  { value: 'coalesce', label: OVERLAP_POLICY_LABELS.coalesce },
  { value: 'queue', label: OVERLAP_POLICY_LABELS.queue },
] as const;

const MISFIRE_OPTIONS = [
  { value: 'skip_stale', label: MISFIRE_POLICY_LABELS.skip_stale },
  { value: 'run_once', label: MISFIRE_POLICY_LABELS.run_once },
  { value: 'skip_all', label: MISFIRE_POLICY_LABELS.skip_all },
] as const;

/**
 * Create & Edit Scheduled Job modal powered by a single `JobDraft` reducer, preset-driven
 * trigger controls, live debounced `scheduler.job.preview`, and collapsed governance policies.
 */
export function SchedulerJobDialog({
  open,
  onOpenChange,
  namespace,
  defaultTimezone,
  editingJob = null,
  onSaved,
}: SchedulerJobDialogProps) {
  const bots = useHomieStore(selectBots);
  const isEditing = editingJob !== null;

  const [draft, dispatch] = useReducer(jobDraftReducer, null, () =>
    createInitialJobDraft(null, ''),
  );
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [triggerDirty, setTriggerDirty] = useState(false);
  const [preview, setPreview] = useState<JobPreviewResponse | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [previewing, setPreviewing] = useState(false);
  const [submitting, setSubmitting] = useState(false);

  const botsRef = useRef(bots);
  botsRef.current = bots;

  const patchDraft = (patch: Partial<JobDraft>) => {
    if (Object.keys(patch).some((k) => TRIGGER_DRAFT_KEYS.has(k as keyof JobDraft))) {
      setTriggerDirty(true);
    }
    dispatch({ type: 'patch', patch });
  };

  // Reset form strictly when opening or changing `editingJob` so live Bot roster updates never
  // wipe in-progress job edits.
  useEffect(() => {
    if (!open) return;
    setPreview(null);
    setPreviewError(null);
    setShowAdvanced(false);
    setTriggerDirty(false);
    dispatch({
      type: 'reset',
      draft: createInitialJobDraft(editingJob, botsRef.current[0]?.id ?? ''),
    });
  }, [editingJob, open]);

  const candidateTrigger = useMemo(
    () => buildTriggerInput(draft, editingJob?.trigger),
    [draft, editingJob?.trigger],
  );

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
        target_kind: draft.targetKind,
        count: 3,
      };
      if (draft.targetKind === 'foreground') {
        req.quiet_policy = draft.quietPolicy;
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
  }, [candidateTrigger, draft.quietPolicy, draft.targetKind, namespace, open]);

  const targetReady =
    draft.targetKind === 'foreground'
      ? draft.prompt.trim().length > 0
      : draft.targetKind === 'bot'
        ? draft.botId.trim().length > 0 && draft.prompt.trim().length > 0
        : draft.targetKind === 'ephemeral_bot'
          ? draft.ephemeralName.trim().length > 0 &&
            draft.ephemeralRole.trim().length > 0 &&
            draft.prompt.trim().length > 0
          : draft.signalSlug.trim().length > 0;

  const canSubmit =
    Boolean(namespace) &&
    draft.title.trim().length > 0 &&
    candidateTrigger !== null &&
    !previewError &&
    targetReady &&
    !submitting;

  async function handleSubmit(ev?: FormEvent) {
    ev?.preventDefault();
    if (!namespace || !canSubmit || !candidateTrigger) return;

    let parsedSignalData: unknown = {};
    if (draft.targetKind === 'signal' && draft.signalDataText.trim()) {
      try {
        parsedSignalData = JSON.parse(draft.signalDataText);
      } catch {
        toast.error('信号数据不是合法 JSON');
        return;
      }
    }

    const tags = draft.tagsText
      .split(/[,，]/u)
      .map((t) => t.trim())
      .filter(Boolean);
    const maxRunsNum = Number.parseInt(draft.maxRunsText.trim(), 10);
    const maxRuns = Number.isFinite(maxRunsNum) && maxRunsNum > 0 ? maxRunsNum : null;

    setSubmitting(true);
    try {
      if (editingJob) {
        const updatePayload: Record<string, unknown> = {
          job_id: editingJob.id,
          title: draft.title.trim(),
          priority: draft.priority,
          overlap_policy: draft.overlapPolicy,
          misfire_policy: draft.misfirePolicy,
          tags,
          max_runs: maxRuns,
        };
        if (triggerDirty) {
          updatePayload.trigger = candidateTrigger;
        }
        if (editingJob.target.kind === 'foreground') {
          updatePayload.quiet_policy = draft.quietPolicy;
        }
        if (editingJob.target.kind === 'signal') {
          updatePayload.data = parsedSignalData;
        } else {
          updatePayload.prompt = draft.prompt.trim();
        }
        await callExtensionJson<JobUpdateResponse>(namespace, 'job.update', updatePayload);
        toast.success(`已更新 ${draft.title.trim()}`);
      } else {
        let target: TargetSpec;
        if (draft.targetKind === 'foreground') {
          target = { kind: 'foreground', prompt: draft.prompt.trim() };
        } else if (draft.targetKind === 'bot') {
          target = { kind: 'bot', bot_id: draft.botId.trim(), prompt: draft.prompt.trim() };
        } else if (draft.targetKind === 'ephemeral_bot') {
          target = {
            kind: 'ephemeral_bot',
            name: draft.ephemeralName.trim(),
            role: draft.ephemeralRole.trim(),
            prompt: draft.prompt.trim(),
          };
        } else {
          target = { kind: 'signal', slug: draft.signalSlug.trim(), data: parsedSignalData };
        }

        const createPayload: Record<string, unknown> = {
          title: draft.title.trim(),
          trigger: candidateTrigger,
          target,
          priority: draft.priority,
          overlap_policy: draft.overlapPolicy,
          misfire_policy: draft.misfirePolicy,
          tags,
        };
        if (draft.targetKind === 'foreground') createPayload.quiet_policy = draft.quietPolicy;
        if (maxRuns !== null) createPayload.max_runs = maxRuns;

        await callExtensionJson<JobCreateResponse>(namespace, 'job.create', createPayload);
        toast.success(`已创建 ${draft.title.trim()}`);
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
        <div className="space-y-1.5">
          <label htmlFor="sched-title" className="block text-xs font-medium text-secondary">
            任务标题
          </label>
          <Input
            id="sched-title"
            value={draft.title}
            onChange={(ev) => patchDraft({ title: ev.target.value })}
            placeholder="例如：每日晚间三行总结 / 每周一早间待办汇总"
            maxLength={120}
          />
        </div>

        <SchedulerTriggerFields
          draft={draft}
          onPatch={patchDraft}
          defaultTimezone={defaultTimezone}
          preview={preview}
          previewError={previewError}
          previewing={previewing}
        />

        <SchedulerTargetFields
          draft={draft}
          onPatch={patchDraft}
          isEditing={isEditing}
          bots={bots}
        />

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
                    value={draft.priority}
                    onValueChange={(priority) => patchDraft({ priority })}
                    label="优先级"
                    className="w-full"
                    options={PRIORITY_OPTIONS}
                  />
                </div>

                {draft.targetKind === 'foreground' ? (
                  <div className="space-y-1">
                    <span className="block text-2xs font-medium text-secondary">勿扰策略</span>
                    <Select
                      value={draft.quietPolicy}
                      onValueChange={(quietPolicy) => patchDraft({ quietPolicy })}
                      label="勿扰策略"
                      className="w-full"
                      options={QUIET_OPTIONS}
                    />
                  </div>
                ) : null}

                <div className="space-y-1">
                  <span className="block text-2xs font-medium text-secondary">重叠策略</span>
                  <Select
                    value={draft.overlapPolicy}
                    onValueChange={(overlapPolicy) => patchDraft({ overlapPolicy })}
                    label="重叠策略"
                    className="w-full"
                    options={OVERLAP_OPTIONS}
                  />
                </div>

                <div className="space-y-1">
                  <span className="block text-2xs font-medium text-secondary">离线漏跑策略</span>
                  <Select
                    value={draft.misfirePolicy}
                    onValueChange={(misfirePolicy) => patchDraft({ misfirePolicy })}
                    label="离线漏跑策略"
                    className="w-full"
                    options={MISFIRE_OPTIONS}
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
                    value={draft.tagsText}
                    onChange={(ev) => patchDraft({ tagsText: ev.target.value })}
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
                    value={draft.maxRunsText}
                    onChange={(ev) =>
                      patchDraft({ maxRunsText: ev.target.value.replace(/[^0-9]/g, '') })
                    }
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
