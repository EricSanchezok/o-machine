import { useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type { BotDetail, BotProjectRef, OracleReasoningEffort } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { formatCompactNumber } from '@/design/format';
import { ArchiveIcon, RefreshIcon } from '@/design/icons';
import {
  Button,
  ConfirmDialog,
  Dialog,
  IconButton,
  Input,
  SectionGroup,
  Select,
  type SelectOption,
  Textarea,
} from '@/design/primitives';
import { type CapabilityEdit, capabilityPatch } from '@/features/bots/capabilities';
import { BotCapabilities } from '@/features/bots/components/BotCapabilities';
import { ModelPicker } from '@/features/models/ModelPicker';
import {
  type EffortSelectValue,
  REASONING_EFFORT_OPTIONS,
  resolveBotModelState,
} from '@/features/models/modelState';
import {
  type WorkspaceNodeInfo,
  type WorkspaceProject,
  workspaceProjectKey,
} from '@/features/workspace/projects';

const UNBOUND_PROJECT_VALUE = '__none__';

export interface BotConfigSheetProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  detail: BotDetail | null;
  nodes: readonly WorkspaceNodeInfo[];
  projects: readonly WorkspaceProject[];
  onArchived: (botId: string) => void;
}

function encodeProjectValue(project: BotProjectRef | null): string {
  return project ? workspaceProjectKey(project.node, project.workspaceId) : UNBOUND_PROJECT_VALUE;
}

function decodeProjectValue(raw: string): BotProjectRef | null {
  if (!raw || raw === UNBOUND_PROJECT_VALUE) return null;
  const idx = raw.indexOf('::');
  if (idx <= 0) return null;
  return { node: raw.slice(0, idx), workspaceId: raw.slice(idx + 2) };
}

export function BotConfigSheet({
  open,
  onOpenChange,
  detail,
  nodes,
  projects,
  onArchived,
}: BotConfigSheetProps) {
  const oracle = useHomieStore((s) => s.oracle);
  const patchBot = useHomieStore((s) => s.patchBot);
  const summarizeBotProfile = useHomieStore((s) => s.summarizeBotProfile);
  const closeBot = useHomieStore((s) => s.closeBot);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);

  const [name, setName] = useState('');
  const [role, setRole] = useState('');
  const [instructions, setInstructions] = useState('');
  const [instructionsDirty, setInstructionsDirty] = useState(false);
  const [projectValue, setProjectValue] = useState(UNBOUND_PROJECT_VALUE);
  const [capabilityEdit, setCapabilityEdit] = useState<CapabilityEdit | null>(null);
  const [model, setModel] = useState<string | null>(null);
  const [effort, setEffort] = useState<EffortSelectValue>('auto');
  const [saving, setSaving] = useState(false);
  const [summarizing, setSummarizing] = useState(false);
  const [confirmArchive, setConfirmArchive] = useState(false);
  const [archiving, setArchiving] = useState(false);

  const hydratedBotIdRef = useRef<string | null>(null);

  // Hydrate form state strictly on open or Bot identity transition so 30Hz streaming updates
  // never wipe out in-progress operator edits.
  useEffect(() => {
    if (!open || !detail) {
      hydratedBotIdRef.current = null;
      return;
    }
    if (hydratedBotIdRef.current === detail.id) {
      return;
    }
    hydratedBotIdRef.current = detail.id;
    setName(detail.name);
    setRole(detail.role);
    setInstructions(detail.instructions ?? '');
    setInstructionsDirty(false);
    setProjectValue(encodeProjectValue(detail.project));
    setCapabilityEdit(null);
    setModel(detail.model);
    setEffort(detail.reasoningEffort ?? 'auto');
    setConfirmArchive(false);
  }, [detail, open]);

  const isArchived = detail?.status === 'closed';
  const nextProject = useMemo(() => decodeProjectValue(projectValue), [projectValue]);

  const projectOptions = useMemo<SelectOption<string>[]>(() => {
    const list: SelectOption<string>[] = [
      { value: UNBOUND_PROJECT_VALUE, label: '通用（不绑定目录）' },
    ];
    const seen = new Set<string>([UNBOUND_PROJECT_VALUE]);
    for (const p of projects) {
      const val = workspaceProjectKey(p.node, p.workspaceId);
      seen.add(val);
      list.push({
        value: val,
        label: nodes.length > 1 ? `${p.nodeLabel} · ${p.name}` : p.name,
      });
    }
    if (detail?.project) {
      const val = encodeProjectValue(detail.project);
      if (!seen.has(val)) {
        list.push({
          value: val,
          label: `${detail.project.workspaceId}（节点离线）`,
        });
      }
    }
    return list;
  }, [detail?.project, nodes.length, projects]);

  const resolvedModel = useMemo(() => resolveBotModelState(model, oracle), [model, oracle]);
  const showEffort = resolvedModel.supportsReasoning !== false;

  const policyLocked =
    !capabilityEdit &&
    (detail?.mountedScope.kind === 'all_except' || detail?.mountedScope.kind === 'custom_policy');

  async function handleReSummarize() {
    if (!detail || summarizing || isArchived) return;
    setSummarizing(true);
    try {
      const updated = await summarizeBotProfile(detail.id);
      setName(updated.detail.name);
      setRole(updated.detail.role);
      toast.success('已重新概括标题与职责');
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSummarizing(false);
    }
  }

  async function handleSave() {
    if (!detail || saving || isArchived) return;
    const trimmedName = name.trim();
    const trimmedRole = role.trim();
    if (!trimmedName || !trimmedRole) {
      toast.error('名称与职责不能为空');
      return;
    }

    const prevProjectVal = encodeProjectValue(detail.project);
    const projectChanged = projectValue !== prevProjectVal;
    const nextEffort: OracleReasoningEffort | null =
      showEffort && effort !== 'auto' ? effort : null;
    const trimmedInstructions = instructions.trim();
    const origInstructions = (detail.instructions ?? '').trim();
    const shouldMutateInstructions = instructionsDirty && trimmedInstructions !== origInstructions;
    if (policyLocked && projectChanged) return;

    setSaving(true);
    try {
      await patchBot({
        botId: detail.id,
        name: trimmedName !== detail.name ? trimmedName : null,
        role: trimmedRole !== detail.role ? trimmedRole : null,
        instructions:
          shouldMutateInstructions && trimmedInstructions.length > 0 ? trimmedInstructions : null,
        clearInstructions:
          shouldMutateInstructions &&
          trimmedInstructions.length === 0 &&
          origInstructions.length > 0,
        project: projectChanged ? nextProject : null,
        clearProject: projectChanged && nextProject === null,
        ...capabilityPatch(capabilityEdit, nextProject !== null),
        model:
          model === detail.model
            ? { action: 'unchanged' }
            : model
              ? { action: 'set', value: model }
              : { action: 'clear' },
        reasoningEffort:
          nextEffort === detail.reasoningEffort
            ? { action: 'unchanged' }
            : nextEffort
              ? { action: 'set', value: nextEffort }
              : { action: 'clear' },
      });
      toast.success('配置已保存');
      onOpenChange(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  }

  async function handleConfirmArchive() {
    if (!detail || archiving) return;
    setArchiving(true);
    try {
      const archivedId = detail.id;
      await closeBot(archivedId);
      toast.success(`已归档 ${detail.name}`);
      setConfirmArchive(false);
      onOpenChange(false);
      onArchived(archivedId);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setArchiving(false);
    }
  }

  if (!detail) return null;

  const totalTokens =
    detail.totalUsage.inputTokens +
    detail.totalUsage.outputTokens +
    detail.totalUsage.reasoningTokens;

  return (
    <>
      <Dialog
        variant="sheet"
        open={open}
        onOpenChange={onOpenChange}
        title="分身配置"
        description={isArchived ? '已归档 · 只读' : undefined}
        footer={
          <div className="flex w-full items-center justify-between gap-2">
            <div>
              {!isArchived ? (
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  disabled={saving || archiving}
                  onClick={() => setConfirmArchive(true)}
                  className="text-err hover:bg-err-wash hover:text-err"
                >
                  <ArchiveIcon className="h-3.5 w-3.5" />
                  <span>归档分身</span>
                </Button>
              ) : null}
            </div>
            <div className="flex items-center gap-2">
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={saving}
                onClick={() => onOpenChange(false)}
              >
                {isArchived ? '关闭' : '取消'}
              </Button>
              {!isArchived ? (
                <Button
                  type="button"
                  size="sm"
                  variant="primary"
                  disabled={saving || !name.trim() || !role.trim()}
                  onClick={() => void handleSave()}
                >
                  {saving ? '保存中…' : '保存'}
                </Button>
              ) : null}
            </div>
          </div>
        }
      >
        <div className="space-y-5">
          {/* Identity */}
          <SectionGroup
            title="身份"
            action={
              !isArchived ? (
                <IconButton
                  label="按近期对话重新概括"
                  tooltipSide="left"
                  disabled={summarizing}
                  onClick={() => void handleReSummarize()}
                  className="h-6 w-6"
                >
                  <RefreshIcon className={cn('h-3.5 w-3.5', summarizing && 'animate-spin')} />
                </IconButton>
              ) : undefined
            }
          >
            <div className="space-y-3 px-4 py-3.5">
              <div className="space-y-1">
                <label htmlFor="bot-cfg-name" className="block text-2xs font-medium text-muted">
                  名称
                </label>
                <Input
                  id="bot-cfg-name"
                  value={name}
                  disabled={isArchived}
                  onChange={(ev) => setName(ev.target.value)}
                />
              </div>

              <div className="space-y-1">
                <label htmlFor="bot-cfg-role" className="block text-2xs font-medium text-muted">
                  职责
                </label>
                <Input
                  id="bot-cfg-role"
                  value={role}
                  disabled={isArchived}
                  onChange={(ev) => setRole(ev.target.value)}
                />
              </div>

              <div className="space-y-1">
                <label htmlFor="bot-cfg-inst" className="block text-2xs font-medium text-muted">
                  系统指令
                </label>
                <Textarea
                  id="bot-cfg-inst"
                  rows={3}
                  value={instructions}
                  disabled={isArchived}
                  onChange={(ev) => {
                    setInstructions(ev.target.value);
                    setInstructionsDirty(true);
                  }}
                  placeholder="可选：补充固定工作约束…"
                />
              </div>
            </div>
          </SectionGroup>

          {/* Project & Capabilities */}
          <SectionGroup title="项目与能力">
            <div className="flex items-center justify-between gap-3 px-4 py-3">
              <span className="shrink-0 text-xs font-medium text-primary">绑定项目</span>
              <Select
                label="绑定项目"
                align="end"
                className="w-[216px] shrink-0"
                value={projectValue}
                disabled={isArchived || policyLocked}
                onValueChange={(value) => {
                  setProjectValue(value);
                  if (capabilityEdit?.kind === 'all') setCapabilityEdit(null);
                }}
                options={projectOptions}
              />
            </div>

            {open && (
              <BotCapabilities
                key={detail.id}
                projectBound={nextProject !== null}
                scope={detail.mountedScope}
                edit={capabilityEdit}
                onEdit={setCapabilityEdit}
                disabled={isArchived || saving}
                policyLocked={policyLocked}
              />
            )}
          </SectionGroup>

          {/* Model & Usage */}
          <SectionGroup title="模型">
            <div className="flex items-center justify-between gap-3 px-4 py-3">
              <span className="text-xs font-medium text-primary">模型</span>
              <ModelPicker
                value={model}
                tone={resolvedModel.tone}
                tooltip={resolvedModel.tooltip}
                allowInherit
                inheritLabel="同分身默认"
                disabled={isArchived}
                providers={oracle.providers}
                routes={oracle.routes}
                models={oracle.models}
                onSelect={(next) => {
                  setModel(next);
                  const nextState = resolveBotModelState(next, oracle);
                  if (nextState.supportsReasoning === false) {
                    setEffort('auto');
                  }
                }}
                onAddProvider={() => {
                  onOpenChange(false);
                  setActiveTab('models');
                }}
              />
            </div>

            {showEffort ? (
              <div className="flex items-center justify-between gap-3 px-4 py-3">
                <span className="shrink-0 text-xs font-medium text-primary">推理强度</span>
                <Select
                  label="推理强度"
                  align="end"
                  className="w-[104px] shrink-0"
                  value={effort}
                  disabled={isArchived}
                  onValueChange={setEffort}
                  options={REASONING_EFFORT_OPTIONS}
                />
              </div>
            ) : null}
          </SectionGroup>

          {detail.totalUsage.calls > 0 ? (
            <details className="px-1 text-xs text-muted">
              <summary className="cursor-pointer py-2">用量与费用</summary>
              累计调用 {detail.totalUsage.calls} 次 · {formatCompactNumber(totalTokens)} 令牌 · 约 $
              {detail.totalUsage.costUsd.toFixed(4)}
            </details>
          ) : null}
        </div>
      </Dialog>

      <ConfirmDialog
        open={confirmArchive}
        onOpenChange={setConfirmArchive}
        title="归档分身"
        confirmLabel="确认归档"
        busy={archiving}
        onConfirm={() => void handleConfirmArchive()}
      >
        <p className="text-xs leading-relaxed text-secondary">
          确定归档 <span className="font-medium text-primary">{detail.name}</span>
          ？归档后该分身将转为只读历史记录并移出活跃列表。
        </p>
      </ConfirmDialog>
    </>
  );
}
