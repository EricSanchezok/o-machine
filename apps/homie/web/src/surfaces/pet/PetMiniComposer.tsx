import { AnimatePresence, motion } from 'motion/react';
import { type FormEvent, type KeyboardEvent, useEffect, useRef, useState } from 'react';
import { formatBridgeError } from '@/bridge/client';
import type { ConnectionState, PetTrayPlacement } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { fileBasename } from '@/design/format';
import { ArrowUpIcon, CloseIcon, FileIcon, PlusIcon, StopIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { useTypingSignal } from '@/design/useTypingSignal';

export interface PetMiniComposerProps {
  connection: ConnectionState;
  dnd: boolean;
  streaming: boolean;
  placement?: PetTrayPlacement;
  draft: string;
  attachments: string[];
  onDraftChange: (value: string) => void;
  onRemoveAttachment: (path: string) => void;
  onPickFiles: () => void;
  onSubmit: () => Promise<void>;
  onCancelTurn: () => void;
  onOpenPanel: () => void;
  onTypingChange: (active: boolean) => void;
  onClose: () => void;
}

/**
 * Lightweight inline quick-chat capsule anchored directly beneath Homie (`PetMiniComposer`).
 *
 * Keeps 95% of everyday chat and Drop-to-Ask file queries right on the desktop companion without
 * forcing Box 2 (`panel`) open. Strictly tokenized against `tokens.css` with zero Panel chunk deps.
 */
export function PetMiniComposer({
  connection,
  dnd,
  streaming,
  placement = 'below',
  draft,
  attachments,
  onDraftChange,
  onRemoveAttachment,
  onPickFiles,
  onSubmit,
  onCancelTurn,
  onOpenPanel,
  onTypingChange,
  onClose,
}: PetMiniComposerProps) {
  const inputRef = useRef<HTMLInputElement | null>(null);
  const composingRef = useRef(false);
  const compositionEndedAtRef = useRef(0);
  const setTypingSignal = useTypingSignal(onTypingChange);

  const [sending, setSending] = useState(false);
  const [errorNote, setErrorNote] = useState<string | null>(null);

  useEffect(() => {
    const focusInput = () => {
      inputRef.current?.focus();
    };
    const raf = requestAnimationFrame(focusInput);
    window.addEventListener('focus', focusInput);
    return () => {
      cancelAnimationFrame(raf);
      window.removeEventListener('focus', focusInput);
    };
  }, []);

  function isImeActive(ev: KeyboardEvent<HTMLInputElement>): boolean {
    return (
      composingRef.current ||
      ev.nativeEvent.isComposing ||
      ev.keyCode === 229 ||
      performance.now() - compositionEndedAtRef.current < 30
    );
  }

  async function handleFormSubmit(ev: FormEvent) {
    ev.preventDefault();
    const hasContent = draft.trim().length > 0 || attachments.length > 0;
    if (streaming && !hasContent) {
      onCancelTurn();
      return;
    }
    if (!hasContent || sending) return;
    setErrorNote(null);
    setTypingSignal(false);
    setSending(true);
    try {
      await onSubmit();
    } catch (err) {
      setErrorNote(formatBridgeError(err));
    } finally {
      setSending(false);
    }
  }

  function handleKeyDown(ev: KeyboardEvent<HTMLInputElement>) {
    if (isImeActive(ev)) {
      if (ev.key === 'Enter') {
        ev.preventDefault();
      }
      if (ev.key === 'Escape') {
        ev.stopPropagation();
      }
      return;
    }
    if (ev.key === 'Escape') {
      ev.preventDefault();
      ev.stopPropagation();
      setTypingSignal(false);
      onClose();
    }
  }

  const enterY = placement === 'above' ? 14 : -14;
  const exitY = placement === 'above' ? 10 : -10;

  if (connection === 'unpaired') {
    return (
      <motion.div
        data-no-drag="true"
        initial={{ opacity: 0, scaleX: 0.55, scaleY: 0.78, y: enterY }}
        animate={{ opacity: 1, scaleX: 1, scaleY: 1, y: 0 }}
        exit={{
          opacity: 0,
          scaleX: 0.72,
          scaleY: 0.85,
          y: exitY,
          transition: { duration: 0.14, ease: 'easeIn' },
        }}
        transition={SPRING_FLUID}
        className="homie-tactile flex w-[268px] items-center justify-between gap-2 rounded-pill py-1.5 pr-1.5 pl-3.5"
      >
        <span className="truncate text-xs text-secondary">尚未连接 O-Machine</span>
        <motion.button
          type="button"
          whileTap={{ scale: 0.94 }}
          transition={SPRING_SNAPPY}
          onClick={onOpenPanel}
          className="homie-tactile-accent shrink-0 cursor-pointer rounded-pill px-3 py-1 text-2xs font-medium text-accent-fg transition-transform outline-none focus:outline-none"
        >
          去连接
        </motion.button>
      </motion.div>
    );
  }

  const hasContent = draft.trim().length > 0 || attachments.length > 0;
  const showStop = streaming && !hasContent;

  return (
    <motion.div
      data-no-drag="true"
      initial={{ opacity: 0, scaleX: 0.55, scaleY: 0.78, y: enterY }}
      animate={{ opacity: 1, scaleX: 1, scaleY: 1, y: 0 }}
      exit={{
        opacity: 0,
        scaleX: 0.72,
        scaleY: 0.85,
        y: exitY,
        transition: { duration: 0.14, ease: 'easeIn' },
      }}
      transition={SPRING_FLUID}
      className="w-[276px] space-y-1.5"
    >
      <AnimatePresence initial={false}>
        {attachments.length > 0 ? (
          <motion.div
            key="pet-attachments"
            initial={{ opacity: 0, y: 4 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: 4 }}
            transition={SPRING_FLUID}
            className="flex max-h-12 flex-wrap justify-center gap-1 overflow-hidden px-1"
          >
            {attachments.slice(0, 3).map((filePath) => (
              <span
                key={filePath}
                className="homie-tactile inline-flex max-w-[126px] items-center gap-1 rounded-pill px-2.5 py-0.5 text-2xs text-secondary"
              >
                <FileIcon className="h-2.5 w-2.5 shrink-0 text-accent" />
                <span className="min-w-0 flex-1 truncate">{fileBasename(filePath)}</span>
                <button
                  type="button"
                  aria-label="移除附件"
                  onClick={() => onRemoveAttachment(filePath)}
                  className="shrink-0 cursor-pointer text-muted transition-colors hover:text-primary"
                >
                  <CloseIcon className="h-2.5 w-2.5" />
                </button>
              </span>
            ))}
            {attachments.length > 3 ? (
              <span className="homie-tactile inline-flex items-center rounded-pill px-2 py-0.5 text-2xs text-muted">
                +{attachments.length - 3}
              </span>
            ) : null}
          </motion.div>
        ) : null}
      </AnimatePresence>

      <form
        onSubmit={(ev) => void handleFormSubmit(ev)}
        className={cn(
          'homie-tactile flex items-center gap-1.5 rounded-pill p-1 transition-shadow',
          streaming && 'homie-tactile-glow',
        )}
      >
        <motion.button
          type="button"
          title="添加文件"
          aria-label="添加文件"
          whileTap={{ scale: 0.9 }}
          transition={SPRING_SNAPPY}
          onClick={onPickFiles}
          className="flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-pill text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary focus:outline-none"
        >
          <PlusIcon className="h-3.5 w-3.5" />
        </motion.button>

        <input
          ref={inputRef}
          type="text"
          value={draft}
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
            onDraftChange(next);
            setErrorNote(null);
            if (!composingRef.current) {
              setTypingSignal(next.trim().length > 0);
            }
          }}
          onBlur={() => setTypingSignal(false)}
          onKeyDown={handleKeyDown}
          placeholder={
            attachments.length > 0
              ? '问点什么…'
              : dnd
                ? '勿扰中 · 发送将自动唤醒…'
                : streaming
                  ? '插一句话…'
                  : '跟 Homie 说点什么…'
          }
          aria-label="桌宠快捷消息"
          className="min-w-0 flex-1 bg-transparent px-0.5 py-1 text-xs text-primary placeholder:text-muted outline-none select-text"
        />

        <motion.button
          type="submit"
          disabled={!showStop && (!hasContent || sending)}
          whileTap={{ scale: 0.9 }}
          transition={SPRING_SNAPPY}
          aria-label={showStop ? '停止' : '发送'}
          className={cn(
            'flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-pill transition-all outline-none disabled:pointer-events-none',
            showStop
              ? 'bg-err text-accent-fg shadow-float'
              : hasContent && !sending
                ? 'homie-tactile-accent text-accent-fg'
                : 'bg-wash-hover text-muted',
          )}
        >
          {showStop ? <StopIcon className="h-3 w-3" /> : <ArrowUpIcon className="h-3.5 w-3.5" />}
        </motion.button>
      </form>

      {errorNote ? (
        <p className="truncate px-2 text-center text-2xs text-err">{errorNote}</p>
      ) : null}
    </motion.div>
  );
}
