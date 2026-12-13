import { AnimatePresence, motion } from 'motion/react';
import {
  type FormEvent,
  type KeyboardEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
} from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { fileBasename } from '@/design/format';
import {
  ArrowUpIcon,
  CloseIcon,
  FileIcon,
  PlusIcon,
  ReplyIcon,
  StopIcon,
  UrgentIcon,
} from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { IconButton } from '@/design/primitives';
import { useTypingSignal } from '@/design/useTypingSignal';
import type { ChatReplyTarget } from '@/features/chat/MessageStream';

export interface ChatComposerProps {
  replyTarget: ChatReplyTarget | null;
  onClearReplyTarget: () => void;
}

export function ChatComposer({ replyTarget, onClearReplyTarget }: ChatComposerProps) {
  const sendMessage = useHomieStore((s) => s.sendMessage);
  const cancelTurn = useHomieStore((s) => s.cancelTurn);
  const interactAvatar = useHomieStore((s) => s.interactAvatar);
  const activeCount = useHomieStore((s) => s.chat.activity.activeCount);
  const connection = useHomieStore((s) => s.machine.connection);

  const streaming = activeCount > 0;

  const [draft, setDraft] = useState('');
  const [attachments, setAttachments] = useState<string[]>([]);
  const [urgent, setUrgent] = useState(false);
  const [dragHover, setDragHover] = useState(false);
  const [sending, setSending] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const composingRef = useRef(false);
  const compositionEndedAtRef = useRef(0);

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
          setAttachments((prev) => Array.from(new Set([...prev, ...paths])));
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
  }, []);

  // Auto-grow textarea cleanly up to 5 lines.
  const adjustHeight = () => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 128)}px`;
  };

  async function handlePickFiles() {
    try {
      const picked = await homieBridge.pickFiles();
      if (picked.length > 0) {
        setAttachments((prev) => Array.from(new Set([...prev, ...picked])));
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function submitDraft() {
    const text = draft.trim();
    if ((!text && attachments.length === 0) || sending) return;
    setTypingSignal(false);
    setSending(true);
    try {
      await sendMessage({
        text: draft,
        attachmentPaths: attachments,
        urgent: streaming && urgent,
        replyTo: replyTarget?.eventId ?? null,
      });
      setDraft('');
      setAttachments([]);
      setUrgent(false);
      onClearReplyTarget();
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
    if (streaming && !draft.trim() && attachments.length === 0) {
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

  const hasContent = draft.trim().length > 0 || attachments.length > 0;
  const showStop = streaming && !hasContent;
  const disabled = connection === 'unpaired';
  const stopLabel = activeCount > 1 ? '停止全部' : '停止';

  return (
    <div className="shrink-0 px-5 pt-1 pb-5">
      <AnimatePresence initial={false}>
        {replyTarget ? (
          <motion.div
            key="chat-reply-bar"
            initial={{ opacity: 0, y: 6 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: 6 }}
            transition={SPRING_FLUID}
            className="mb-2 flex items-center justify-between gap-2 rounded-md bg-wash px-3 py-1.5 text-xs"
          >
            <span className="flex min-w-0 items-center gap-1.5 text-secondary">
              <ReplyIcon className="h-3.5 w-3.5 shrink-0 text-accent" />
              <span className="truncate">{replyTarget.preview}</span>
            </span>
            <button
              type="button"
              aria-label="取消引用"
              onClick={onClearReplyTarget}
              className="flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
            >
              <CloseIcon className="h-3 w-3" />
            </button>
          </motion.div>
        ) : null}

        {attachments.length > 0 ? (
          <motion.div
            key="chat-attachments"
            initial={{ opacity: 0, y: 6 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: 6 }}
            transition={SPRING_FLUID}
            className="mb-2 flex flex-wrap gap-1.5 px-1"
          >
            {attachments.map((filePath) => (
              <span
                key={filePath}
                className="inline-flex items-center gap-1.5 rounded-pill bg-wash px-2.5 py-1 text-xs text-secondary"
              >
                <FileIcon className="h-3 w-3 shrink-0 text-muted" />
                <span className="max-w-36 truncate">{fileBasename(filePath)}</span>
                <button
                  type="button"
                  aria-label="移除附件"
                  onClick={() => setAttachments((prev) => prev.filter((p) => p !== filePath))}
                  className="cursor-pointer text-muted transition-colors hover:text-primary"
                >
                  <CloseIcon className="h-3 w-3" />
                </button>
              </span>
            ))}
          </motion.div>
        ) : null}
      </AnimatePresence>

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
          onClick={() => void handlePickFiles()}
          className="h-8 w-8"
        >
          <PlusIcon className="h-4 w-4" />
        </IconButton>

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
          disabled={disabled || (!showStop && (!hasContent || sending))}
          whileTap={{ scale: 0.9 }}
          transition={SPRING_SNAPPY}
          title={showStop ? stopLabel : '发送'}
          aria-label={showStop ? stopLabel : '发送'}
          className={cn(
            'flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-pill transition-all outline-none disabled:pointer-events-none',
            showStop
              ? 'bg-err text-accent-fg shadow-float'
              : !disabled && hasContent && !sending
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
