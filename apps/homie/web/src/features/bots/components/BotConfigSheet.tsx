import { useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type {
  BotCapabilityGroupItem,
  BotDetail,
  BotProjectRef,
  OracleReasoningEffort,
} from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { formatCompactNumber } from '@/design/format';
import { ArchiveIcon, RefreshIcon } from '@/design/icons';
import {
  Badge,
  Button,
  ConfirmDialog,
  Dialog,
  IconButton,
  Input,
  SectionGroup,
  Select,
  type SelectOption,
  Switch,
  Textarea,
} from '@/design/primitives';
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
  capabilityGroups: readonly BotCapabilityGroupItem[];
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

function formatGroupDisplayName(group: BotCapabilityGroupItem): string {
  if (group.interface) {
    const base = group.interface.split('@')[0];
    if (base === 'memory') return '记忆库';
    if (base === 'scheduler') return '定时任务';
    if (base === 'todo') return '待办清单';
    if (base === 'workspace') return '工作区';
  }
  return group.name.replace(/^ext_/, '');
}

/**
 * Right-side slide-over sheet (`Dialog variant="sheet"`) for editing one specialist Bot's
 * identity (including manual Utility re-summarization), project binding, capability groups,
 * model/reasoning override, and confirmed archival.
 */
export function BotConfigSheet({
  open,
  onOpenChange,
  detail,
  nodes,
  projects,
  capabilityGroups,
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
  const [unrestrictedUnbound, setUnrestrictedUnbound] = useState(true);
  const [selectedNonWsGroups, setSelectedNonWsGroups] = useState<string[]>([]);
  const [capsDirty, setCapsDirty] = useState(false);
  const [overrideReadOnlyPolicy, setOverrideReadOnlyPolicy] = useState(false);
  const [model, setModel] = useState<string | null>(null);
  const [effort, setEffort] = useState<EffortSelectValue>('auto');
  const [saving, setSaving] = useState(false);
  const [summarizing, setSummarizing] = useState(false);
  const [confirmArchive, setConfirmArchive] = useState(false);
  const [archiving, setArchiving] = useState(false);

  const nonWsGroups = useMemo(
    () => capabilityGroups.filter((g) => !g.isWorkspace),
    [capabilityGroups],
  );
  const wsGroupNames = useMemo(
    () => new Set(capabilityGroups.filter((g) => g.isWorkspace).map((g) => g.name)),
    [capabilityGroups],
  );

  const hydratedBotIdRef = useRef<string | null>(null);
  const nonWsGroupsRef = useRef(nonWsGroups);
  nonWsGroupsRef.current = nonWsGroups;
  const wsGroupNamesRef = useRef(wsGroupNames);
  wsGroupNamesRef.current = wsGroupNames;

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
    setCapsDirty(false);
    setOverrideReadOnlyPolicy(false);

    const scope = detail.mountedScope;
    if (scope.kind === 'all') {
      setUnrestrictedUnbound(true);
      setSelectedNonWsGroups(nonWsGroupsRef.current.map((g) => g.name));
    } else if (scope.kind === 'allow_list') {
      setUnrestrictedUnbound(false);
      setSelectedNonWsGroups(scope.groups.filter((g) => !wsGroupNamesRef.current.has(g)));
    } else {
      setUnrestrictedUnbound(true);
      setSelectedNonWsGroups(nonWsGroupsRef.current.map((g) => g.name));
    }
    setModel(detail.model);
    setEffort(detail.reasoningEffort ?? 'auto');
    setConfirmArchive(false);
  }, [detail, open]);

  const isArchived = detail?.status === 'closed';
  const nextProject = useMemo(() => decodeProjectValue(projectValue), [projectValue]);

  const boundWorkspaceGroup = useMemo(() => {
    if (!nextProject) return null;
    const owner = `ext:${nextProject.node}`;
    return capabilityGroups.find((g) => g.isWorkspace && g.owner === owner) ?? null;
  }, [capabilityGroups, nextProject]);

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

  const isReadOnlyPolicy =
    detail !== null &&
    (detail.mountedScope.kind === 'all_except' || detail.mountedScope.kind === 'custom_policy') &&
    !overrideReadOnlyPolicy;

  function toggleNonWsGroup(groupName: string, checked: boolean) {
    setCapsDirty(true);
    setSelectedNonWsGroups((prev) => {
      if (checked) {
        return prev.includes(groupName) ? prev : [...prev, groupName];
      }
      return prev.filter((item) => item !== groupName);
    });
  }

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
    const shouldMutateCaps = capsDirty || projectChanged;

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
        capabilityGroups: !shouldMutateCaps
          ? null
          : nextProject
            ? selectedNonWsGroups
            : unrestrictedUnbound
              ? null
              : selectedNonWsGroups,
        clearCapabilityRestriction: shouldMutateCaps && !nextProject && unrestrictedUnbound,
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
                disabled={isArchived}
                onValueChange={setProjectValue}
                options={projectOptions}
              />
            </div>

            {boundWorkspaceGroup ? (
              <div className="flex items-center justify-between gap-3 px-4 py-2.5">
                <div className="min-w-0">
                  <div className="flex items-center gap-1.5">
                    <span className="truncate text-xs font-medium text-primary">工作区执行</span>
                    <Badge tone="accent">项目锁定</Badge>
                  </div>
                  <p className="truncate font-mono text-2xs text-muted">
                    {boundWorkspaceGroup.name} · {boundWorkspaceGroup.toolCount} 工具
                  </p>
                </div>
                <Switch label="工作区执行" checked disabled onCheckedChange={() => {}} />
              </div>
            ) : null}

            {isReadOnlyPolicy ? (
              <div className="space-y-2 px-4 py-3">
                <div className="flex items-center justify-between gap-2">
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5">
                      <span className="text-xs font-medium text-primary">
                        {detail.mountedScope.kind === 'all_except'
                          ? '排除模式能力策略'
                          : '高级策略规则'}
                      </span>
                      <Badge tone="neutral">只读保留</Badge>
                    </div>
                    <p className="mt-0.5 text-2xs text-muted">
                      {detail.mountedScope.kind === 'all_except'
                        ? `已排除：${detail.mountedScope.deniedGroups.join(', ') || '（无）'}`
                        : '该分身使用自定义工具/多层策略，修改其他设置时将完整保留。'}
                    </p>
                  </div>
                  {!isArchived ? (
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      onClick={() => {
                        setOverrideReadOnlyPolicy(true);
                        setUnrestrictedUnbound(false);
                        setSelectedNonWsGroups(nonWsGroups.map((g) => g.name));
                        setCapsDirty(true);
                      }}
                    >
                      重置为白名单
                    </Button>
                  ) : null}
                </div>
              </div>
            ) : (
              <>
                {!nextProject ? (
                  <div className="flex items-center justify-between gap-3 px-4 py-2.5">
                    <span className="text-xs font-medium text-primary">继承全部可用能力</span>
                    <Switch
                      label="继承全部可用能力"
                      checked={unrestrictedUnbound}
                      disabled={isArchived}
                      onCheckedChange={(checked) => {
                        setUnrestrictedUnbound(checked);
                        setCapsDirty(true);
                      }}
                    />
                  </div>
                ) : null}

                {(nextProject || !unrestrictedUnbound) && nonWsGroups.length > 0
                  ? nonWsGroups.map((group) => {
                      const checked = selectedNonWsGroups.includes(group.name);
                      return (
                        <div
                          key={group.name}
                          className="flex items-center justify-between gap-3 px-4 py-2.5"
                        >
                          <div className="min-w-0">
                            <span className="block truncate text-xs font-medium text-primary">
                              {formatGroupDisplayName(group)}
                            </span>
                            <span className="block truncate font-mono text-2xs text-muted">
                              {group.name} · {group.toolCount} 工具
                            </span>
                          </div>
                          <Switch
                            label={group.name}
                            checked={checked}
                            disabled={isArchived}
                            onCheckedChange={(v) => toggleNonWsGroup(group.name, v)}
                          />
                        </div>
                      );
                    })
                  : null}
              </>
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
            <p className="px-1 text-right font-mono text-2xs text-muted tabular-nums">
              累计 {detail.totalUsage.calls} 次调用 · {formatCompactNumber(totalTokens)} tokens · $
              {detail.totalUsage.costUsd.toFixed(4)}
            </p>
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
