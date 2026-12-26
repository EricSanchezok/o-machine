import { AnimatePresence, motion } from 'motion/react';
import {
  type FormEvent,
  type KeyboardEvent,
  type Ref,
  useCallback,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import {
  CHAT_DRAFT,
  EMPTY_UPLOAD_IDS,
  evaluateStagedAttachments,
  resolveStagedUploads,
} from '@/bridge/draftUploads';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  ArrowUpIcon,
  CloseIcon,
  FolderOpenIcon,
  PlusIcon,
  ReplyIcon,
  StopIcon,
  UrgentIcon,
} from '@/design/icons';
import { ComposerAttachmentStrip } from '@/design/MessageAttachments';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { IconButton } from '@/design/primitives';
import { useTypingSignal } from '@/design/useTypingSignal';
import type { ReplyEditor } from '@/features/answers/MessageAnswer';
import type { ChatReplyTarget } from '@/features/chat/MessageStream';

export interface ChatComposerProps {
  ref?: Ref<ReplyEditor>;
  replyTarget: ChatReplyTarget | null;
  onOpenLibrary?: () => void;
  onClearReplyTarget: () => void;
}

export function ChatComposer({
  ref,
  replyTarget,
  onOpenLibrary,
  onClearReplyTarget,
}: ChatComposerProps) {
  const sendMessage = useHomieStore((s) => s.sendMessage);
  const cancelTurn = useHomieStore((s) => s.cancelTurn);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const stageDraftFiles = useHomieStore((s) => s.stageDraftFiles);
  const cancelBlobUpload = useHomieStore((s) => s.cancelBlobUpload);
  const retryBlobUpload = useHomieStore((s) => s.retryBlobUpload);
  const blobUploads = useHomieStore((s) => s.blobUploads);
  const uploadIds = useHomieStore((s) => s.draftUploadIds[CHAT_DRAFT] ?? EMPTY_UPLOAD_IDS);
  const activeCount = useHomieStore((s) => s.chat.activity.activeCount);
  const connection = useHomieStore((s) => s.machine.connection);

  const streaming = activeCount > 0;

  const [draft, setDraft] = useState('');
  const [urgent, setUrgent] = useState(false);
  const [dragHover, setDragHover] = useState(false);
  const [sending, setSending] = useState(false);
  const submitting = useRef(false);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const composingRef = useRef(false);
  const compositionEndedAtRef = useRef(0);

  const stagedItems = useMemo(
    () => resolveStagedUploads(uploadIds, blobUploads),
    [uploadIds, blobUploads],
  );
  const attachmentGate = useMemo(
    () => evaluateStagedAttachments(stagedItems, uploadIds.length),
    [stagedItems, uploadIds.length],
  );

  const addFiles = useCallback(
    async (paths?: string[]) => {
      try {
        await stageDraftFiles(CHAT_DRAFT, paths);
      } catch (err) {
        toast.error(formatBridgeError(err));
      }
    },
    [stageDraftFiles],
  );

  const handleTypingChange = useCallback(
    (active: boolean) => {
      void interactAvatar({ kind: 'typing', active });
    },
    [interactAvatar],
  );
  const setTypingSignal = useTypingSignal(handleTypingChange);

  // Focus input smoothly whenever the user picks a message to reply to.
  useEffect(() => {
    if (replyTarget) {
      textareaRef.current?.focus();
    }
  }, [replyTarget]);

  // Subscribe to native Tauri file drag-and-drop events via bridge.
  useEffect(() => {
    let disposed = false;
    let cleanup: (() => void) | undefined;
    void homieBridge
      .onFileDrop(
        (paths) => {
          void addFiles(paths);
        },
        (hovering) => setDragHover(hovering),
      )
      .then((unlisten) => {
        if (disposed) {
          unlisten();
          return;
        }
        cleanup = unlisten;
      })
      .catch((error) => {
        if (!disposed) toast.error(formatBridgeError(error));
      });
    return () => {
      disposed = true;
      cleanup?.();
    };
  }, [addFiles]);

  // Auto-grow textarea cleanly up to 5 lines.
  const adjustHeight = useCallback(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 128)}px`;
  }, []);
  useImperativeHandle(
    ref,
    () => ({
      append(message: string) {
        if (sending) return;
        setDraft((previous) => (previous ? `${previous}\n${message}` : message));
        textareaRef.current?.focus();
        requestAnimationFrame(adjustHeight);
      },
    }),
    [adjustHeight, sending],
  );

  function handleRemoveUpload(uploadId: string) {
    void cancelBlobUpload(uploadId).catch((err) => toast.error(formatBridgeError(err)));
  }

  function handleRetryUpload(uploadId: string) {
    void retryBlobUpload(uploadId).catch((err) => toast.error(formatBridgeError(err)));
  }

  async function submitDraft() {
    const text = draft.trim();
    if (
      (!text && stagedItems.length === 0) ||
      !attachmentGate.allReady ||
      submitting.current ||
      connection === 'unpaired'
    )
      return;
    setTypingSignal(false);
    submitting.current = true;
    setSending(true);
    try {
      await sendMessage({
        text: draft,
        uploadIds: stagedItems.map((it) => it.uploadId),
        urgent: streaming && urgent,
        replyTo: replyTarget?.eventId ?? null,
      });
      setDraft((current) => (current === draft ? '' : current));
      setUrgent(false);
      onClearReplyTarget();
      requestAnimationFrame(() => {
        if (textareaRef.current?.value === '') textareaRef.current.style.height = 'auto';
      });
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      submitting.current = false;
      setSending(false);
    }
  }

  function handleFormSubmit(ev: FormEvent) {
    ev.preventDefault();
    if (streaming && !draft.trim() && stagedItems.length === 0) {
      void cancelTurn().catch((err) => toast.error(formatBridgeError(err)));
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
    if (ev.key === 'Escape' && replyTarget) {
      ev.preventDefault();
      ev.stopPropagation();
      onClearReplyTarget();
      return;
    }
    if (ev.key === 'Enter' && !ev.shiftKey) {
      ev.preventDefault();
      void submitDraft();
    }
  }

  const hasContent = draft.trim().length > 0 || stagedItems.length > 0;
  const showStop = streaming && !hasContent;
  const disabled = connection === 'unpaired';
  const canSend = !disabled && hasContent && attachmentGate.allReady && !sending;
  const stopLabel = activeCount > 1 ? '停止全部' : '停止';
  const submitLabel = showStop ? stopLabel : (attachmentGate.blockingReason ?? '发送');

  return (
    <div className="shrink-0 px-5 pt-1 pb-5">
      <AnimatePresence initial={false}>
        {replyTarget ? (
          <motion.div
            key="chat-reply-bar"
            initial={{ opacity: 0, height: 0, y: 4 }}
            animate={{ opacity: 1, height: 'auto', y: 0 }}
            exit={{ opacity: 0, height: 0, y: 4 }}
            transition={SPRING_FLUID}
            className="overflow-hidden"
          >
            <div className="mb-2 flex items-center">
              <div className="inline-flex max-w-[min(100%,420px)] items-center gap-1.5 rounded-pill bg-wash py-1 pr-1.5 pl-2.5 text-2xs">
                <ReplyIcon className="h-3 w-3 shrink-0 text-muted" />
                <span className="shrink-0 font-medium text-muted">{replyTarget.senderLabel}</span>
                <span className="min-w-0 truncate text-secondary">{replyTarget.preview}</span>
                <motion.button
                  type="button"
                  whileTap={{ scale: 0.86 }}
                  transition={SPRING_SNAPPY}
                  aria-label="取消引用"
                  onClick={onClearReplyTarget}
                  className="ml-0.5 flex h-4 w-4 shrink-0 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                >
                  <CloseIcon className="h-2.5 w-2.5" />
                </motion.button>
              </div>
            </div>
          </motion.div>
        ) : null}
      </AnimatePresence>

      <ComposerAttachmentStrip
        items={stagedItems}
        onRemove={handleRemoveUpload}
        onRetry={handleRetryUpload}
      />

      <form
        onSubmit={handleFormSubmit}
        className={cn(
          'homie-tactile flex items-end gap-1.5 rounded-lg px-2.5 py-1.5 transition-shadow',
          (streaming || dragHover) && 'homie-tactile-glow',
        )}
      >
        <IconButton
          label="添加文件"
          tooltipSide="top"
          disabled={disabled}
          onClick={() => void addFiles()}
          className="h-8 w-8"
        >
          <PlusIcon className="h-4 w-4" />
        </IconButton>
        {onOpenLibrary && (
          <IconButton
            label="资料空间"
            tooltipSide="top"
            disabled={disabled}
            onClick={onOpenLibrary}
            className="h-8 w-8"
          >
            <FolderOpenIcon className="h-4 w-4" />
          </IconButton>
        )}

        <textarea
          ref={textareaRef}
          rows={1}
          value={draft}
          disabled={disabled}
          onCompositionStart={() => {
            composingRef.current = true;
          }}
          onCompositionEnd={(ev) => {
            composingRef.current = false;
            compositionEndedAtRef.current = performance.now();
            setTypingSignal(ev.currentTarget.value.trim().length > 0);
          }}
          onChange={(ev) => {
            const next = ev.target.value;
            setDraft(next);
            adjustHeight();
            if (!composingRef.current) {
              setTypingSignal(next.trim().length > 0);
            }
          }}
          onBlur={() => setTypingSignal(false)}
          onKeyDown={handleKeyDown}
          placeholder={dragHover ? '松开添加附件…' : streaming ? '随时发下一条…' : '说点什么…'}
          aria-label="消息输入"
          className="homie-scroll max-h-32 min-w-0 flex-1 resize-none bg-transparent py-1.5 text-base leading-snug text-primary placeholder:text-muted outline-none select-text disabled:opacity-45"
        />

        {streaming && hasContent ? (
          <IconButton
            label={urgent ? '已开启紧急插话' : '紧急插话'}
            tooltipSide="top"
            active={urgent}
            onClick={() => setUrgent((u) => !u)}
            className={cn('h-8 w-8', urgent && 'bg-accent-wash text-accent')}
          >
            <UrgentIcon className="h-4 w-4" />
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
            'flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-pill transition-all outline-none disabled:pointer-events-none',
            showStop
              ? 'bg-err text-accent-fg shadow-float'
              : canSend
                ? 'homie-tactile-accent text-accent-fg'
                : 'bg-wash-hover text-muted',
          )}
        >
          {showStop ? <StopIcon className="h-3.5 w-3.5" /> : <ArrowUpIcon className="h-4 w-4" />}
        </motion.button>
      </form>
    </div>
  );
}
