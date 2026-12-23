import { Tooltip } from '@base-ui/react/tooltip';
import { motion } from 'motion/react';
import { type FormEvent, type KeyboardEvent, useEffect, useMemo, useRef, useState } from 'react';
import { formatBridgeError } from '@/bridge/client';
import { evaluateStagedAttachments } from '@/bridge/draftUploads';
import type { BlobUploadItem, ConnectionState, PetTrayPlacement } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { ArrowUpIcon, PlusIcon, StopIcon } from '@/design/icons';
import { ComposerAttachmentStrip } from '@/design/MessageAttachments';
import { SPRING_SNAPPY } from '@/design/motion';
import { useTypingSignal } from '@/design/useTypingSignal';

const COMPOSER_ENTER_TRANSITION = {
  duration: 0.18,
  delay: 0.04,
  ease: [0.22, 1, 0.36, 1] as const,
};

export interface PetMiniComposerProps {
  connection: ConnectionState;
  dnd: boolean;
  streaming: boolean;
  placement?: PetTrayPlacement;
  draft: string;
  attachments: readonly BlobUploadItem[];
  expectedAttachmentCount?: number;
  className?: string;
  onDraftChange: (value: string) => void;
  onRemoveAttachment: (uploadId: string) => void;
  onRetryAttachment: (uploadId: string) => void;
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
  expectedAttachmentCount,
  className,
  onDraftChange,
  onRemoveAttachment,
  onRetryAttachment,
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
  const attachmentGate = useMemo(
    () => evaluateStagedAttachments(attachments, expectedAttachmentCount),
    [attachments, expectedAttachmentCount],
  );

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
    const hasContent = draft.trim().length > 0 || attachmentGate.hasAttachments;
    if (streaming && !hasContent) {
      onCancelTurn();
      return;
    }
    if (!hasContent || !attachmentGate.allReady || sending) return;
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

  const enterY = placement === 'above' ? 6 : -6;
  const exitY = placement === 'above' ? 4 : -4;
  const tooltipSide = placement === 'above' ? 'top' : 'bottom';

  if (connection === 'unpaired') {
    return (
      <motion.div
        data-no-drag="true"
        initial={{ opacity: 0, scale: 0.93, y: enterY }}
        animate={{ opacity: 1, scale: 1, y: 0 }}
        exit={{
          opacity: 0,
          scale: 0.95,
          y: exitY,
          transition: { duration: 0.12, ease: 'easeIn' },
        }}
        transition={COMPOSER_ENTER_TRANSITION}
        className={cn(
          'homie-tactile flex w-[268px] items-center justify-between gap-2 rounded-pill py-1.5 pr-1.5 pl-3.5',
          className,
        )}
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

  const hasContent = draft.trim().length > 0 || attachmentGate.hasAttachments;
  const showStop = streaming && !hasContent;
  const canSend = hasContent && attachmentGate.allReady && !sending;
  const submitLabel = showStop ? '停止' : (attachmentGate.blockingReason ?? '发送');

  return (
    <motion.div
      data-no-drag="true"
      initial={{ opacity: 0, scale: 0.93, y: enterY }}
      animate={{ opacity: 1, scale: 1, y: 0 }}
      exit={{
        opacity: 0,
        scale: 0.95,
        y: exitY,
        transition: { duration: 0.12, ease: 'easeIn' },
      }}
      transition={COMPOSER_ENTER_TRANSITION}
      className={cn('w-[276px] space-y-1.5', className)}
    >
      <ComposerAttachmentStrip
        items={attachments}
        onRemove={onRemoveAttachment}
        onRetry={onRetryAttachment}
        variant="compact"
        maxVisible={6}
        tooltipSide={tooltipSide}
      />

      <form
        onSubmit={(ev) => void handleFormSubmit(ev)}
        className={cn(
          'homie-tactile flex items-center gap-1.5 rounded-pill p-1 transition-shadow',
          streaming && 'homie-tactile-glow',
        )}
      >
        <Tooltip.Root>
          <Tooltip.Trigger
            render={
              <motion.button
                type="button"
                aria-label="添加文件"
                whileTap={{ scale: 0.9 }}
                transition={SPRING_SNAPPY}
                onClick={onPickFiles}
                className="flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-pill text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary focus:outline-none"
              >
                <PlusIcon className="h-3.5 w-3.5" />
              </motion.button>
            }
          />
          <Tooltip.Portal>
            <Tooltip.Positioner
              side={tooltipSide}
              sideOffset={6}
              collisionPadding={8}
              className="z-70"
            >
              <Tooltip.Popup className="rounded-pill bg-floating px-2.5 py-1 text-2xs font-medium text-primary shadow-float transition-[transform,opacity] duration-150 ease-out select-none data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
                添加文件
              </Tooltip.Popup>
            </Tooltip.Positioner>
          </Tooltip.Portal>
        </Tooltip.Root>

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
          disabled={!showStop && !canSend}
          whileTap={{ scale: 0.9 }}
          transition={SPRING_SNAPPY}
          title={submitLabel}
          aria-label={submitLabel}
          className={cn(
            'flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-pill transition-all outline-none disabled:pointer-events-none',
            showStop
              ? 'bg-err text-accent-fg shadow-float'
              : canSend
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
