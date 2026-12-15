import { motion } from 'motion/react';
import {
  type FormEvent,
  type KeyboardEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { BotDetail, BotProjectRef, OracleReasoningEffort } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  ArrowUpIcon,
  CaretDownIcon,
  CheckIcon,
  FolderIcon,
  PlusIcon,
  StopIcon,
  UrgentIcon,
} from '@/design/icons';
import {
  ComposerAttachmentStrip,
  evaluateStagedAttachments,
  resolveStagedUploads,
} from '@/design/MessageAttachments';
import { SPRING_SNAPPY } from '@/design/motion';
import { IconButton, Popover } from '@/design/primitives';
import {
  botDraftKey,
  newBotDraftKey,
  useBotWorkspaceStore,
} from '@/features/bots/botWorkspaceStore';
import {
  type EffortSelectValue,
  REASONING_EFFORT_OPTIONS,
  resolveBotModelState,
} from '@/features/models/modelState';
import type { WorkspaceNodeInfo, WorkspaceProject } from '@/features/workspace/projects';

export interface BotComposerProps {
  /** `true` when composing the initial message of a new unsaved Bot draft. */
  isDraft: boolean;
  /** Active Bot detail when chatting in an existing thread; `null` for draft or while loading. */
  detail: BotDetail | null;
  nodes: readonly WorkspaceNodeInfo[];
  projects: readonly WorkspaceProject[];
}

function compactModelLabel(model: string | null, fallbackLabel: string): string {
  if (!model) return fallbackLabel;
  const slash = model.indexOf('/');
  return slash >= 0 ? model.slice(slash + 1) : model;
}

const EMPTY_UPLOAD_IDS: string[] = [];

/**
 * IME-safe multimodal composer for specialist Bots (instant draft spawn & live thread talk)
 * with Codex-style inline Project (draft), Model, and Reasoning Effort pills and persisted drafts.
 */
export function BotComposer({ isDraft, detail, nodes, projects }: BotComposerProps) {
  const connection = useHomieStore((s) => s.machine.connection);
  const activeMachine = useHomieStore((s) => s.machine.activeMachine);
  const oracle = useHomieStore((s) => s.oracle);
  const blobUploads = useHomieStore((s) => s.blobUploads);
  const stageBlobUploads = useHomieStore((s) => s.stageBlobUploads);
  const cancelBlobUpload = useHomieStore((s) => s.cancelBlobUpload);
  const retryBlobUpload = useHomieStore((s) => s.retryBlobUpload);
  const spawnBot = useHomieStore((s) => s.spawnBot);
  const talkBot = useHomieStore((s) => s.talkBot);
  const patchBot = useHomieStore((s) => s.patchBot);
  const stopBot = useHomieStore((s) => s.stopBot);

  const draftKey = isDraft
    ? newBotDraftKey(activeMachine)
    : detail
      ? botDraftKey(activeMachine, detail.id)
      : '__loading__';

  const draftProject = useBotWorkspaceStore((s) => s.draftProject);
  const draftModel = useBotWorkspaceStore((s) => s.draftModel);
  const draftReasoningEffort = useBotWorkspaceStore((s) => s.draftReasoningEffort);
  const draftFocusSeq = useBotWorkspaceStore((s) => s.draftFocusSeq);
  const draft = useBotWorkspaceStore((s) => s.draftTexts[draftKey] ?? '');
  const uploadIds = useBotWorkspaceStore((s) => s.draftUploadIds[draftKey] ?? EMPTY_UPLOAD_IDS);
  const setDraftProject = useBotWorkspaceStore((s) => s.setDraftProject);
  const setDraftModel = useBotWorkspaceStore((s) => s.setDraftModel);
  const setDraftReasoningEffort = useBotWorkspaceStore((s) => s.setDraftReasoningEffort);
  const setDraftText = useBotWorkspaceStore((s) => s.setDraftText);
  const setDraftUploadIds = useBotWorkspaceStore((s) => s.setDraftUploadIds);
  const clearDraft = useBotWorkspaceStore((s) => s.clearDraft);
  const selectBot = useBotWorkspaceStore((s) => s.selectBot);

  const stagedItems = useMemo(
    () => resolveStagedUploads(uploadIds, blobUploads),
    [uploadIds, blobUploads],
  );
  const attachmentGate = useMemo(
    () => evaluateStagedAttachments(stagedItems, uploadIds.length),
    [stagedItems, uploadIds.length],
  );

  const [urgent, setUrgent] = useState(false);
  const [dragHover, setDragHover] = useState(false);
  const [sending, setSending] = useState(false);
  const [modelOpen, setModelOpen] = useState(false);
  const [effortOpen, setEffortOpen] = useState(false);
  const [projectOpen, setProjectOpen] = useState(false);

  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const composingRef = useRef(false);
  const compositionEndedAtRef = useRef(0);

  const isArchived = !isDraft && detail?.status === 'closed';
  const running = !isDraft && detail?.status === 'running';
  const loadingThread = !isDraft && detail === null;

  const currentModel = isDraft ? draftModel : (detail?.model ?? null);
  const currentEffort = isDraft ? draftReasoningEffort : (detail?.reasoningEffort ?? null);
  const resolvedModel = useMemo(
    () => resolveBotModelState(currentModel, oracle),
    [currentModel, oracle],
  );
  const showEffort = resolvedModel.supportsReasoning !== false;

  const modelChoices = useMemo(() => {
    const enabledProviders = new Set(oracle.providers.filter((p) => p.enabled).map((p) => p.id));
    const activeRoutes = oracle.routes.filter((r) => r.enabled).map((r) => r.alias);
    const qualifiedModels = oracle.models
      .filter((m) => enabledProviders.size === 0 || enabledProviders.has(m.provider))
      .map((m) => `${m.provider}/${m.model}`);
    return { activeRoutes, qualifiedModels };
  }, [oracle.models, oracle.providers, oracle.routes]);

  // Reset transient urgent flag when switching Bot scopes while preserving persisted drafts.
  // biome-ignore lint/correctness/useExhaustiveDependencies: intentional reset when switching Bot target
  useEffect(() => {
    setUrgent(false);
  }, [draftKey]);

  // Keep textarea height synced smoothly when restoring persisted multi-line drafts.
  // biome-ignore lint/correctness/useExhaustiveDependencies: draftKey + draft determine intrinsic textarea height
  useLayoutEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 128)}px`;
  }, [draftKey, draft]);

  // Focus composer smoothly whenever clicking global '+' or a project '+' to start a new Bot.
  useEffect(() => {
    if (!isDraft || draftFocusSeq === 0) return;
    textareaRef.current?.focus();
  }, [isDraft, draftFocusSeq]);

  const stageIncomingPaths = useCallback(
    async (paths: string[]) => {
      if (paths.length === 0) return;
      const curIds = useBotWorkspaceStore.getState().draftUploadIds[draftKey] ?? [];
      const liveMap = useHomieStore.getState().blobUploads;
      const existingPaths = new Set(
        resolveStagedUploads(curIds, liveMap).map((it) => it.localPath),
      );
      const fresh = Array.from(
        new Set(paths.map((p) => p.trim()).filter((p) => p.length > 0 && !existingPaths.has(p))),
      );
      if (fresh.length === 0) return;
      try {
        const created = await stageBlobUploads(fresh);
        if (created.length > 0) {
          const latestIds = useBotWorkspaceStore.getState().draftUploadIds[draftKey] ?? [];
          setDraftUploadIds(draftKey, [...latestIds, ...created.map((it) => it.uploadId)]);
        }
      } catch (err) {
        toast.error(formatBridgeError(err));
      }
    },
    [draftKey, setDraftUploadIds, stageBlobUploads],
  );

  useEffect(() => {
    if (isArchived || loadingThread) return;
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void homieBridge
      .onFileDrop(
        (paths) => {
          void stageIncomingPaths(paths);
        },
        (hovering) => setDragHover(hovering),
      )
      .then((unlisten) => {
        if (disposed) {
          unlisten();
          return;
        }
        cleanup = unlisten;
      });
    return () => {
      disposed = true;
      cleanup?.();
    };
  }, [isArchived, loadingThread, stageIncomingPaths]);

  async function handlePickFiles() {
    if (loadingThread) return;
    try {
      const picked = await homieBridge.pickFiles();
      if (picked.length > 0) {
        await stageIncomingPaths(picked);
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  function handleRemoveUpload(uploadId: string) {
    setDraftUploadIds(
      draftKey,
      uploadIds.filter((id) => id !== uploadId),
    );
    void cancelBlobUpload(uploadId);
  }

  function handleRetryUpload(uploadId: string) {
    void retryBlobUpload(uploadId).catch((err) => toast.error(formatBridgeError(err)));
  }

  async function handleSelectModel(nextModel: string | null) {
    setModelOpen(false);
    const nextResolved = resolveBotModelState(nextModel, oracle);
    const clearUnsupportedEffort =
      nextResolved.supportsReasoning === false && currentEffort !== null;

    if (isDraft) {
      setDraftModel(nextModel);
      if (clearUnsupportedEffort) setDraftReasoningEffort(null);
      return;
    }
    if (!detail) return;

    try {
      await patchBot({
        botId: detail.id,
        name: null,
        role: null,
        instructions: null,
        clearInstructions: false,
        project: null,
        clearProject: false,
        capabilityGroups: null,
        clearCapabilityRestriction: false,
        model: nextModel ? { action: 'set', value: nextModel } : { action: 'clear' },
        reasoningEffort: clearUnsupportedEffort ? { action: 'clear' } : { action: 'unchanged' },
      });
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleSelectEffort(nextVal: EffortSelectValue) {
    setEffortOpen(false);
    const nextEffort: OracleReasoningEffort | null = nextVal === 'auto' ? null : nextVal;
    if (isDraft) {
      setDraftReasoningEffort(nextEffort);
      return;
    }
    if (!detail) return;
    try {
      await patchBot({
        botId: detail.id,
        name: null,
        role: null,
        instructions: null,
        clearInstructions: false,
        project: null,
        clearProject: false,
        capabilityGroups: null,
        clearCapabilityRestriction: false,
        model: { action: 'unchanged' },
        reasoningEffort: nextEffort ? { action: 'set', value: nextEffort } : { action: 'clear' },
      });
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function submitDraft() {
    const text = draft.trim();
    if (
      (!text && stagedItems.length === 0) ||
      !attachmentGate.allReady ||
      sending ||
      isArchived ||
      loadingThread
    ) {
      return;
    }
    setSending(true);
    try {
      const readyUploadIds = stagedItems.map((it) => it.uploadId);
      if (isDraft) {
        const created = await spawnBot({
          name: null,
          role: null,
          instructions: null,
          project: draftProject,
          capabilityGroups: null,
          model: draftModel,
          reasoningEffort: showEffort ? draftReasoningEffort : null,
          text: draft,
          uploadIds: readyUploadIds,
          autoTitle: true,
        });
        selectBot(created.detail.id);
      } else if (detail) {
        await talkBot({
          botId: detail.id,
          text: draft,
          uploadIds: readyUploadIds,
          urgent: running && urgent,
        });
      }
      clearDraft(draftKey);
      setUrgent(false);
      requestAnimationFrame(() => {
        if (textareaRef.current) textareaRef.current.style.height = 'auto';
      });
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSending(false);
    }
  }

  function handleFormSubmit(ev: FormEvent) {
    ev.preventDefault();
    if (running && !draft.trim() && stagedItems.length === 0 && detail) {
      void stopBot(detail.id).catch((err) => toast.error(formatBridgeError(err)));
      return;
    }
    void submitDraft();
  }

  function handleKeyDown(ev: KeyboardEvent<HTMLTextAreaElement>) {
    const imeActive =
      composingRef.current ||
      ev.nativeEvent.isComposing ||
      ev.keyCode === 229 ||
      performance.now() - compositionEndedAtRef.current < 30;
    if (imeActive) return;
    if (ev.key === 'Enter' && !ev.shiftKey) {
      ev.preventDefault();
      void submitDraft();
    }
  }

  if (isArchived) {
    return (
      <div className="shrink-0 border-t border-hairline px-6 py-3 text-center text-xs text-muted select-none">
        已归档 · 只读记录
      </div>
    );
  }

  const hasContent = draft.trim().length > 0 || stagedItems.length > 0;
  const showStop = Boolean(running && !hasContent);
  const disabled = connection === 'unpaired' || loadingThread;
  const canSend = !disabled && hasContent && attachmentGate.allReady && !sending;
  const submitLabel = showStop ? '停止' : (attachmentGate.blockingReason ?? '发送');
  const effortLabel =
    REASONING_EFFORT_OPTIONS.find((opt) => opt.value === (currentEffort ?? 'auto'))?.label ??
    '自动';
  const draftProjectObj = draftProject
    ? projects.find(
        (p) => p.node === draftProject.node && p.workspaceId === draftProject.workspaceId,
      )
    : null;
  const draftProjectLabel = draftProjectObj
    ? nodes.length > 1
      ? `${draftProjectObj.nodeLabel} · ${draftProjectObj.name}`
      : draftProjectObj.name
    : draftProject
      ? draftProject.workspaceId
      : '通用';

  return (
    <div className="shrink-0 px-5 pt-1 pb-5">
      <ComposerAttachmentStrip
        items={stagedItems}
        onRemove={handleRemoveUpload}
        onRetry={handleRetryUpload}
      />

      <form
        onSubmit={handleFormSubmit}
        className={cn(
          'homie-tactile rounded-lg px-3 pt-2 pb-2 transition-shadow',
          (running || dragHover) && 'homie-tactile-glow',
        )}
      >
        <textarea
          ref={textareaRef}
          rows={1}
          value={draft}
          disabled={disabled}
          onCompositionStart={() => {
            composingRef.current = true;
          }}
          onCompositionEnd={() => {
            composingRef.current = false;
            compositionEndedAtRef.current = performance.now();
          }}
          onChange={(ev) => {
            if (!loadingThread) {
              setDraftText(draftKey, ev.target.value);
            }
          }}
          onKeyDown={handleKeyDown}
          placeholder={
            dragHover
              ? '松开添加附件…'
              : isDraft
                ? '描述你要完成的任务…'
                : running
                  ? '追加指示，或点右侧停止…'
                  : '继续给分身下达任务…'
          }
          aria-label="分身任务输入"
          className="homie-scroll max-h-32 w-full resize-none bg-transparent py-1 text-base leading-snug text-primary placeholder:text-muted outline-none select-text disabled:opacity-45"
        />

        <div className="mt-1.5 flex items-center justify-between gap-2">
          <div className="flex min-w-0 flex-wrap items-center gap-1">
            <IconButton
              label="添加文件"
              tooltipSide="top"
              disabled={disabled}
              onClick={() => void handlePickFiles()}
              className="h-7 w-7"
            >
              <PlusIcon className="h-3.5 w-3.5" />
            </IconButton>

            {isDraft && projects.length > 0 ? (
              <Popover
                open={projectOpen}
                onOpenChange={setProjectOpen}
                align="start"
                side="top"
                sideOffset={6}
                className="w-56 p-1"
                trigger={
                  <button
                    type="button"
                    className="inline-flex h-7 max-w-40 cursor-pointer items-center gap-1 rounded-pill bg-wash px-2.5 text-2xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                  >
                    <FolderIcon className="h-3 w-3 shrink-0 text-muted" />
                    <span className="truncate">{draftProjectLabel}</span>
                    <CaretDownIcon className="h-2.5 w-2.5 shrink-0 text-muted" />
                  </button>
                }
              >
                <div className="homie-scroll max-h-52 space-y-0.5 overflow-y-auto">
                  <button
                    type="button"
                    onClick={() => {
                      setDraftProject(null);
                      setProjectOpen(false);
                    }}
                    className="flex w-full cursor-pointer items-center justify-between rounded-sm px-2 py-1.5 text-left text-xs text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
                  >
                    <span>通用（不绑目录）</span>
                    {draftProject === null ? <CheckIcon className="h-3 w-3 text-accent" /> : null}
                  </button>
                  {projects.map((p) => {
                    const ref: BotProjectRef = { node: p.node, workspaceId: p.workspaceId };
                    const selected =
                      draftProject?.node === p.node && draftProject?.workspaceId === p.workspaceId;
                    return (
                      <button
                        key={`${p.node}-${p.workspaceId}`}
                        type="button"
                        onClick={() => {
                          setDraftProject(ref);
                          setProjectOpen(false);
                        }}
                        className="flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-xs text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
                      >
                        <span className="min-w-0 truncate">
                          {nodes.length > 1 ? `${p.nodeLabel} · ${p.name}` : p.name}
                        </span>
                        {selected ? <CheckIcon className="h-3 w-3 shrink-0 text-accent" /> : null}
                      </button>
                    );
                  })}
                </div>
              </Popover>
            ) : null}

            <Popover
              open={modelOpen}
              onOpenChange={setModelOpen}
              align="start"
              side="top"
              sideOffset={6}
              className="w-60 p-1"
              trigger={
                <button
                  type="button"
                  disabled={disabled}
                  className="inline-flex h-7 max-w-44 cursor-pointer items-center gap-1 rounded-pill bg-wash px-2.5 font-mono text-2xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary disabled:opacity-45"
                >
                  <span className="truncate">{compactModelLabel(currentModel, '默认模型')}</span>
                  <CaretDownIcon className="h-2.5 w-2.5 shrink-0 text-muted" />
                </button>
              }
            >
              <div className="homie-scroll max-h-56 space-y-0.5 overflow-y-auto">
                <button
                  type="button"
                  onClick={() => void handleSelectModel(null)}
                  className="flex w-full cursor-pointer items-center justify-between rounded-sm px-2 py-1.5 text-left text-xs text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
                >
                  <span>同分身默认</span>
                  {currentModel === null ? <CheckIcon className="h-3 w-3 text-accent" /> : null}
                </button>
                {modelChoices.activeRoutes.map((alias) => (
                  <button
                    key={alias}
                    type="button"
                    onClick={() => void handleSelectModel(alias)}
                    className="flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left font-mono text-xs text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
                  >
                    <span className="truncate">{alias}</span>
                    {currentModel === alias ? (
                      <CheckIcon className="h-3 w-3 shrink-0 text-accent" />
                    ) : null}
                  </button>
                ))}
                {modelChoices.qualifiedModels.map((qualified) => (
                  <button
                    key={qualified}
                    type="button"
                    onClick={() => void handleSelectModel(qualified)}
                    className="flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left font-mono text-xs text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
                  >
                    <span className="truncate">{qualified}</span>
                    {currentModel === qualified ? (
                      <CheckIcon className="h-3 w-3 shrink-0 text-accent" />
                    ) : null}
                  </button>
                ))}
              </div>
            </Popover>

            {showEffort ? (
              <Popover
                open={effortOpen}
                onOpenChange={setEffortOpen}
                align="start"
                side="top"
                sideOffset={6}
                className="w-32 p-1"
                trigger={
                  <button
                    type="button"
                    disabled={disabled}
                    className="inline-flex h-7 cursor-pointer items-center gap-1 rounded-pill bg-wash px-2.5 text-2xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary disabled:opacity-45"
                  >
                    <span>推理 · {effortLabel}</span>
                    <CaretDownIcon className="h-2.5 w-2.5 shrink-0 text-muted" />
                  </button>
                }
              >
                <div className="space-y-0.5">
                  {REASONING_EFFORT_OPTIONS.map((opt) => {
                    const active = (currentEffort ?? 'auto') === opt.value;
                    return (
                      <button
                        key={opt.value}
                        type="button"
                        onClick={() => void handleSelectEffort(opt.value)}
                        className="flex w-full cursor-pointer items-center justify-between rounded-sm px-2 py-1.5 text-left text-xs text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
                      >
                        <span>{opt.label}</span>
                        {active ? <CheckIcon className="h-3 w-3 text-accent" /> : null}
                      </button>
                    );
                  })}
                </div>
              </Popover>
            ) : null}
          </div>

          <div className="flex shrink-0 items-center gap-1">
            {running && hasContent ? (
              <IconButton
                label={urgent ? '已开启紧急插话' : '紧急插话'}
                tooltipSide="top"
                active={urgent}
                onClick={() => setUrgent((u) => !u)}
                className={cn('h-7 w-7', urgent && 'bg-accent-wash text-accent')}
              >
                <UrgentIcon className="h-3.5 w-3.5" />
              </IconButton>
            ) : null}

            <motion.button
              type="submit"
              disabled={disabled || (!showStop && !canSend)}
              whileTap={{ scale: 0.9 }}
              transition={SPRING_SNAPPY}
              title={submitLabel}
              aria-label={submitLabel}
              className={cn(
                'flex h-7.5 w-7.5 shrink-0 cursor-pointer items-center justify-center rounded-pill transition-all outline-none disabled:pointer-events-none',
                showStop
                  ? 'bg-err text-accent-fg shadow-float'
                  : canSend
                    ? 'homie-tactile-accent text-accent-fg'
                    : 'bg-wash-hover text-muted',
              )}
            >
              {showStop ? (
                <StopIcon className="h-3.5 w-3.5" />
              ) : (
                <ArrowUpIcon className="h-4 w-4" />
              )}
            </motion.button>
          </div>
        </div>
      </form>
    </div>
  );
}
