import { AnimatePresence, motion } from 'motion/react';
import { type FormEvent, type KeyboardEvent, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { ArrowUpIcon, CloseIcon, FileIcon, PlusIcon, StopIcon, UrgentIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { IconButton } from '@/design/primitives';

function fileBasename(rawPath: string): string {
  const parts = rawPath.split(/[/\\]/);
  return parts.at(-1) || rawPath;
}

export function ChatComposer() {
  const sendMessage = useHomieStore((s) => s.sendMessage);
  const cancelTurn = useHomieStore((s) => s.cancelTurn);
  const streaming = useHomieStore((s) => s.chat.stream.active);
  const connection = useHomieStore((s) => s.machine.connection);
  const stagedAttachments = useHomieStore((s) => s.stagedAttachments);
  const consumeStagedAttachments = useHomieStore((s) => s.consumeStagedAttachments);

  const [draft, setDraft] = useState('');
  const [attachments, setAttachments] = useState<string[]>([]);
  const [urgent, setUrgent] = useState(false);
  const [dragHover, setDragHover] = useState(false);
  const [sending, setSending] = useState(false);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const typingActiveRef = useRef(false);
  const typingTimerRef = useRef<number | null>(null);

  function setTypingSignal(active: boolean) {
    if (typingTimerRef.current !== null) {
      window.clearTimeout(typingTimerRef.current);
      typingTimerRef.current = null;
    }
    if (typingActiveRef.current !== active) {
      typingActiveRef.current = active;
      void homieBridge.interactAvatar({ kind: 'typing', active });
    }
    if (active) {
      typingTimerRef.current = window.setTimeout(() => {
        typingTimerRef.current = null;
        if (typingActiveRef.current) {
          typingActiveRef.current = false;
          void homieBridge.interactAvatar({ kind: 'typing', active: false });
        }
      }, 1600);
    }
  }

  useEffect(() => {
    return () => {
      if (typingTimerRef.current !== null) window.clearTimeout(typingTimerRef.current);
      if (typingActiveRef.current) {
        typingActiveRef.current = false;
        void homieBridge.interactAvatar({ kind: 'typing', active: false });
      }
    };
  }, []);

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

  // Consume Drop-to-Ask files handed off from Box 1 (`pet`) and focus the composer immediately.
  useEffect(() => {
    if (stagedAttachments.length === 0) return;
    const incoming = consumeStagedAttachments();
    if (incoming.length === 0) return;
    setAttachments((prev) => Array.from(new Set([...prev, ...incoming])));
    requestAnimationFrame(() => {
      textareaRef.current?.focus();
    });
  }, [consumeStagedAttachments, stagedAttachments]);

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
      });
      setDraft('');
      setAttachments([]);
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
    if (streaming && !draft.trim() && attachments.length === 0) {
      void cancelTurn().catch((err) => toast.error(formatBridgeError(err)));
      return;
    }
    void submitDraft();
  }

  function handleKeyDown(ev: KeyboardEvent<HTMLTextAreaElement>) {
    if (ev.key === 'Enter' && !ev.shiftKey && !ev.nativeEvent.isComposing) {
      ev.preventDefault();
      void submitDraft();
    }
  }

  const hasContent = draft.trim().length > 0 || attachments.length > 0;
  const showStop = streaming && !hasContent;
  const disabled = connection === 'unpaired';

  return (
    <div className="shrink-0 px-5 pt-1 pb-5">
      <AnimatePresence initial={false}>
        {attachments.length > 0 ? (
          <motion.div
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
          'flex items-end gap-1.5 rounded-lg bg-floating px-2.5 py-1.5 backdrop-blur-xl transition-shadow',
          streaming || dragHover ? 'shadow-glow' : 'shadow-float',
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
          onChange={(ev) => {
            const next = ev.target.value;
            setDraft(next);
            adjustHeight();
            setTypingSignal(next.trim().length > 0);
          }}
          onBlur={() => setTypingSignal(false)}
          onKeyDown={handleKeyDown}
          placeholder={dragHover ? '松开添加附件…' : streaming ? '随时插话…' : '说点什么…'}
          aria-label="消息输入"
          className="homie-scroll max-h-32 min-w-0 flex-1 resize-none bg-transparent py-1.5 text-base leading-snug text-primary placeholder:text-muted outline-none disabled:opacity-45"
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
          aria-label={showStop ? '停止' : '发送'}
          className={cn(
            'flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-pill transition-colors outline-none disabled:pointer-events-none disabled:opacity-35',
            showStop ? 'bg-err text-accent-fg' : 'bg-accent text-accent-fg hover:bg-accent-hover',
          )}
        >
          {showStop ? <StopIcon className="h-3.5 w-3.5" /> : <ArrowUpIcon className="h-4 w-4" />}
        </motion.button>
      </form>
    </div>
  );
}
