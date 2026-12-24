import { motion } from 'motion/react';
import { type ReactNode, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { ChatPart, MessageOrigin } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { CaretDownIcon, CaretUpIcon } from '@/design/icons';
import { type AttachmentChatPart, MessageAttachmentGroup } from '@/design/MessageAttachments';

/**
 * Trigger collapse only once rendered text exceeds ~7.2 lines (`164px` at `text-base` `14px` *
 * `1.625` line-height) so a 6.5-line message never collapses by half a line just to show a toggle.
 * When collapsed, `max-h-36` (`144px`) cleanly displays ~6 lines with `.user-text-collapse-mask`.
 */
const COLLAPSE_TRIGGER_PX = 164;

/** Formats a semantic non-self `MessageOrigin` into feather-light plain text (`null` for self). */
export function formatMessageOrigin(origin: MessageOrigin | null | undefined): string | null {
  if (!origin) return null;
  const label = origin.label?.trim() || null;
  switch (origin.kind) {
    case 'foreground':
      return '主脑';
    case 'bot':
      return label ? `分身 · ${label}` : '分身';
    case 'scheduler':
      return label ? `定时任务 · ${label}` : '定时任务';
    case 'cli':
      return label ? `CLI · ${label}` : 'CLI';
    case 'external_client':
      return label ? `终端 · ${label}` : '其他终端';
    case 'extension':
      return label ? `扩展 · ${label}` : '扩展';
    case 'system':
      return label ? `系统 · ${label}` : '系统';
  }
}

export interface CollapsibleUserTextProps {
  msgId: string;
  texts: readonly string[];
  /** Auto-expand when the host highlights/jumps to this message (e.g. reply-quote jump). */
  forceExpanded?: boolean;
}

/**
 * Renders User message text inside a bubble, automatically collapsing text taller than ~7 lines
 * down to ~6 lines with a seamless bottom mask. Clicking collapsed text expands in place; once
 * expanded, text stays 100% selectable/copyable and only collapses via the quiet bottom `收起`.
 */
export function CollapsibleUserText({
  msgId,
  texts,
  forceExpanded = false,
}: CollapsibleUserTextProps) {
  const contentRef = useRef<HTMLDivElement | null>(null);
  const [overflows, setOverflows] = useState(false);
  const [expanded, setExpanded] = useState(forceExpanded);
  const combinedKey = texts.join('\n\n');

  useEffect(() => {
    if (forceExpanded) {
      setExpanded(true);
    }
  }, [forceExpanded]);

  // Pre-paint height check + ResizeObserver so long messages collapse before first paint and adapt
  // cleanly if the Panel width changes. `scrollHeight` stays full-height even while `overflow-hidden`.
  // biome-ignore lint/correctness/useExhaustiveDependencies: re-measure whenever text content changes
  useLayoutEffect(() => {
    const el = contentRef.current;
    if (!el) return;

    const measure = () => {
      const next = el.scrollHeight > COLLAPSE_TRIGGER_PX;
      setOverflows((prev) => (prev === next ? prev : next));
    };

    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [combinedKey]);

  const isCollapsed = overflows && !expanded;

  return (
    <div>
      <div className="relative">
        <div
          ref={contentRef}
          className={cn(
            'space-y-2',
            isCollapsed && 'max-h-36 overflow-hidden user-text-collapse-mask',
          )}
        >
          {texts.map((text, idx) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: immutable positional text segments within one message
            <p key={`${msgId}-t-${idx}`} className="whitespace-pre-wrap break-words select-text">
              {text}
            </p>
          ))}
        </div>
        {isCollapsed ? (
          <button
            type="button"
            aria-label="展开消息全文"
            onClick={() => setExpanded(true)}
            className="absolute inset-0 cursor-pointer bg-transparent outline-none"
          />
        ) : null}
      </div>

      {overflows ? (
        <div className="mt-1 flex justify-end">
          <button
            type="button"
            onClick={() => setExpanded((prev) => !prev)}
            className="inline-flex cursor-pointer items-center gap-0.5 text-2xs text-muted transition-colors outline-none hover:text-primary"
          >
            <span>{expanded ? '收起' : '展开'}</span>
            {expanded ? <CaretUpIcon className="h-3 w-3" /> : <CaretDownIcon className="h-3 w-3" />}
          </button>
        </div>
      ) : null}
    </div>
  );
}

export interface UserMessageContentProps {
  msgId: string;
  parts: readonly ChatPart[];
  /** Auto-expand long text when jumped to / highlighted. */
  forceExpanded?: boolean;
  /** Optional bubble surface utility (defaults to neutral `bg-wash` for Bot workbench). */
  surfaceClassName?: string;
  /** Optional adaptive corner radius utility (defaults to `rounded-md rounded-br-[4px]`). */
  bubbleRadiusClassName?: string;
  /** Optional reply-quote block rendered inside the top of the text bubble (or above attachments). */
  quoteHeader?: ReactNode;
  /** Plays a spring nudge and warm accent glow directly on the bubble when jumped to. */
  highlighted?: boolean;
}

/**
 * Shared right-aligned User message content renderer for both Foreground (`MessageStream`) and
 * Specialist Bots (`BotMessageStream`):
 * - Attachments always render above text and are never swallowed by text collapse.
 * - Attachment-only messages render clean cards/media directly with zero empty text bubble.
 */
export function UserMessageContent({
  msgId,
  parts,
  forceExpanded = false,
  surfaceClassName = 'bg-wash',
  bubbleRadiusClassName = 'rounded-md rounded-br-[4px]',
  quoteHeader,
  highlighted = false,
}: UserMessageContentProps) {
  const attachments: AttachmentChatPart[] = [];
  const texts: string[] = [];

  for (const part of parts) {
    if (part.type === 'attachment') {
      attachments.push(part);
    } else if (part.type === 'text' && part.text.length > 0) {
      texts.push(part.text);
    }
  }

  const jumpTransition = { duration: 0.36, ease: [0.22, 1, 0.36, 1] as const };

  return (
    <div className="flex min-w-0 max-w-[min(80%,calc(100%-96px))] flex-col items-end gap-1.5">
      {texts.length === 0 && quoteHeader ? (
        <motion.div
          animate={highlighted ? { scale: [1, 1.022, 1] } : { scale: 1 }}
          transition={jumpTransition}
          className={cn(
            'max-w-full px-2.5 py-1.5',
            bubbleRadiusClassName,
            surfaceClassName,
            highlighted && 'homie-bubble-jump-highlight',
          )}
        >
          {quoteHeader}
        </motion.div>
      ) : null}

      {attachments.length > 0 ? (
        <motion.div
          animate={highlighted && texts.length === 0 ? { scale: [1, 1.022, 1] } : { scale: 1 }}
          transition={jumpTransition}
          className={cn(
            'max-w-full rounded-md',
            highlighted && texts.length === 0 && 'homie-bubble-jump-highlight',
          )}
        >
          <MessageAttachmentGroup msgId={msgId} parts={attachments} align="end" />
        </motion.div>
      ) : null}

      {texts.length > 0 ? (
        <motion.div
          animate={highlighted ? { scale: [1, 1.022, 1] } : { scale: 1 }}
          transition={jumpTransition}
          className={cn(
            'max-w-full px-3.5 py-2 text-base leading-relaxed text-primary',
            bubbleRadiusClassName,
            surfaceClassName,
            highlighted && 'homie-bubble-jump-highlight',
          )}
        >
          {quoteHeader ? <div className="mb-1.5">{quoteHeader}</div> : null}
          <CollapsibleUserText msgId={msgId} texts={texts} forceExpanded={forceExpanded} />
        </motion.div>
      ) : null}
    </div>
  );
}
