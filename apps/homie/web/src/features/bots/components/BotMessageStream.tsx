import { AnimatePresence, motion } from 'motion/react';
import { Fragment, useCallback, useLayoutEffect, useRef, useState } from 'react';
import type {
  BotProcessBlock,
  BotThreadMessage,
  BotThreadSnapshot,
  ChatPart,
} from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { useCopyFeedback } from '@/design/clipboard';
import { cn } from '@/design/cn';
import { ArrowDownIcon, CheckIcon, CopyIcon } from '@/design/icons';
import { Markdown } from '@/design/Markdown';
import {
  type AttachmentChatPart,
  formatTimeDivider,
  MessageAttachmentGroup,
  shouldShowTimeDivider,
} from '@/design/MessageAttachments';
import { ITEM_VARIANTS, SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { ScrollArea } from '@/design/primitives';
import { formatMessageOrigin, UserMessageContent } from '@/design/UserMessageContent';
import { MessageAnswer } from '@/features/answers/MessageAnswer';
import { BotProcessBlockView } from '@/features/bots/components/BotProcessBlockView';

function extractText(parts: readonly ChatPart[]): string {
  return parts
    .filter((p): p is Extract<ChatPart, { type: 'text' }> => p.type === 'text')
    .map((p) => p.text)
    .join('\n\n')
    .trim();
}

function CopyTextButton({ text }: { text: string }) {
  const { copied, copy } = useCopyFeedback();
  if (!text) return null;
  return (
    <button
      type="button"
      aria-label="复制内容"
      title="复制"
      onClick={() => void copy(text)}
      className="pointer-events-none inline-flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-sm text-muted opacity-0 transition-all outline-none group-hover:pointer-events-auto group-hover:opacity-100 hover:bg-wash hover:text-primary"
    >
      {copied ? (
        <CheckIcon className="h-3.5 w-3.5 text-ok" />
      ) : (
        <CopyIcon className="h-3.5 w-3.5" />
      )}
    </button>
  );
}

function BotMessageItem({
  message,
  defaultProcessOpen = false,
  spacingClass,
}: {
  message: BotThreadMessage;
  defaultProcessOpen?: boolean;
  spacingClass?: string;
}) {
  const copyableText = extractText(message.parts);

  if (message.role === 'user') {
    const originLabel = formatMessageOrigin(message.origin);
    return (
      <motion.div
        variants={ITEM_VARIANTS}
        initial={false}
        animate="animate"
        transition={SPRING_FLUID}
        className={cn('group flex flex-col items-end gap-1', spacingClass)}
      >
        {originLabel ? (
          <span className="pr-0.5 text-2xs leading-none text-muted select-none">{originLabel}</span>
        ) : null}
        <div className="flex w-full max-w-full items-end justify-end gap-1.5">
          <CopyTextButton text={copyableText} />
          <UserMessageContent msgId={message.id} parts={message.parts} />
        </div>
        <MessageAnswer message={message} />
      </motion.div>
    );
  }

  const hasProcess = Boolean(
    message.process && (message.process.items.length > 0 || message.process.lastError),
  );
  const attachments: AttachmentChatPart[] = [];
  const texts: string[] = [];
  for (const part of message.parts) {
    if (part.type === 'attachment') {
      attachments.push(part);
    } else if (part.type === 'text' && part.text.length > 0) {
      texts.push(part.text);
    }
  }

  return (
    <motion.div
      variants={ITEM_VARIANTS}
      initial={false}
      animate="animate"
      transition={SPRING_FLUID}
      className={cn('group flex flex-col items-start', spacingClass)}
    >
      <div className="w-full space-y-1.5">
        {hasProcess && message.process ? (
          <div className="max-w-[94%]">
            <BotProcessBlockView block={message.process} defaultOpen={defaultProcessOpen} />
          </div>
        ) : null}

        {attachments.length > 0 || texts.length > 0 ? (
          <div className="flex max-w-full items-end gap-1.5">
            <div
              className={cn(
                'min-w-0 space-y-2',
                copyableText ? 'max-w-[calc(100%-30px)]' : 'max-w-[94%]',
              )}
            >
              {texts.map((text, idx) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: message text parts are immutable positional segments
                <Markdown key={`${message.id}-p-${idx}`}>{text}</Markdown>
              ))}
              {attachments.length > 0 ? (
                <MessageAttachmentGroup msgId={message.id} parts={attachments} align="start" />
              ) : null}
            </div>
            {copyableText ? (
              <div className="shrink-0 pb-0.5">
                <CopyTextButton text={copyableText} />
              </div>
            ) : null}
          </div>
        ) : null}
        <MessageAnswer message={message} />
      </div>
    </motion.div>
  );
}

export interface BotMessageStreamProps {
  thread: BotThreadSnapshot;
}

/**
 * Full-width transparent Codex/Claude-Code style execution stream for a specialist `Bot`:
 * renders uncollapsed narrative text beats separated by unified chronological `BotProcessBlockView`
 * accordions plus live streaming progress.
 */
export function BotMessageStream({ thread }: BotMessageStreamProps) {
  const loadBotHistory = useHomieStore((s) => s.loadBotHistory);

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const nearBottomRef = useRef(true);
  const loadingOlderRef = useRef(false);
  const pendingPrependHeightRef = useRef<number | null>(null);
  const prevBotIdRef = useRef(thread.detail.id);
  const liveOpenRef = useRef(false);
  const carryOpenToMsgIdRef = useRef<string | null>(null);
  const prevMsgCountRef = useRef(thread.messages.length);
  const [showJumpDown, setShowJumpDown] = useState(false);

  const scrollToBottom = useCallback((smooth = false) => {
    const el = viewportRef.current;
    if (!el) return;
    if (smooth) {
      el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
    } else {
      el.scrollTop = el.scrollHeight;
    }
    nearBottomRef.current = true;
    setShowJumpDown(false);
  }, []);

  if (prevBotIdRef.current !== thread.detail.id) {
    prevBotIdRef.current = thread.detail.id;
    nearBottomRef.current = true;
    pendingPrependHeightRef.current = null;
    liveOpenRef.current = false;
    carryOpenToMsgIdRef.current = null;
    prevMsgCountRef.current = thread.messages.length;
  }

  // If the user explicitly opened the live process pill before this beat settled, keep the
  // freshly committed process block open so their view never snaps shut mid-inspection.
  if (thread.messages.length > prevMsgCountRef.current) {
    const newest = thread.messages.at(-1);
    if (liveOpenRef.current && newest?.role === 'assistant' && newest.process) {
      carryOpenToMsgIdRef.current = newest.id;
      liveOpenRef.current = false;
    }
  }
  prevMsgCountRef.current = thread.messages.length;

  const isRunning = thread.detail.status === 'running';
  const liveProcess: BotProcessBlock | null = thread.liveProcess;
  const firstMsgId = thread.messages[0]?.id;
  const latestMsgId = thread.messages.at(-1)?.id;
  const liveItemCount = liveProcess?.items.length ?? 0;
  const liveLastItem = liveProcess?.items.at(-1);
  const liveLastItemLen =
    liveLastItem?.type === 'reasoning' ? liveLastItem.text.length : liveItemCount;
  const liveTextLen = thread.liveText.length;

  // biome-ignore lint/correctness/useExhaustiveDependencies: pre-paint scroll anchoring on prepend, bot switch, and live stream growth
  useLayoutEffect(() => {
    const el = viewportRef.current;
    if (pendingPrependHeightRef.current !== null && el) {
      el.scrollTop = Math.max(0, el.scrollHeight - pendingPrependHeightRef.current);
      pendingPrependHeightRef.current = null;
      return;
    }
    if (nearBottomRef.current) {
      scrollToBottom(false);
    }
  }, [
    thread.detail.id,
    firstMsgId,
    latestMsgId,
    liveItemCount,
    liveLastItemLen,
    liveTextLen,
    isRunning,
    scrollToBottom,
  ]);

  const handleScroll = useCallback(() => {
    const el = viewportRef.current;
    if (!el || el.clientHeight === 0) return;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    const isNear = distFromBottom < 72;
    nearBottomRef.current = isNear;
    setShowJumpDown(!isNear && thread.messages.length > 0);

    if (
      el.scrollHeight > el.clientHeight + 24 &&
      el.scrollTop < 28 &&
      thread.hasMoreHistory &&
      !loadingOlderRef.current
    ) {
      loadingOlderRef.current = true;
      const prevFirst = thread.messages[0]?.id;
      pendingPrependHeightRef.current = el.scrollHeight;
      void loadBotHistory({
        botId: thread.detail.id,
        beforeId: thread.oldestEventId,
        limit: 60,
      })
        .then((next) => {
          if (next.messages[0]?.id === prevFirst) {
            pendingPrependHeightRef.current = null;
          }
        })
        .catch(() => {
          pendingPrependHeightRef.current = null;
        })
        .finally(() => {
          loadingOlderRef.current = false;
        });
    }
  }, [
    loadBotHistory,
    thread.detail.id,
    thread.hasMoreHistory,
    thread.messages,
    thread.oldestEventId,
  ]);

  return (
    <div className="relative min-h-0 flex-1">
      <ScrollArea
        feathered
        viewportRef={viewportRef}
        onScroll={handleScroll}
        className="h-full"
        viewportClassName="px-6 pt-4 pb-8"
      >
        {thread.messages.map((msg, idx) => {
          const prev = thread.messages[idx - 1];
          const showDivider = shouldShowTimeDivider(prev?.timestampMs, msg.timestampMs);
          const spacingClass = showDivider
            ? 'mt-2'
            : idx === 0
              ? ''
              : prev?.role === 'assistant' && msg.role === 'assistant'
                ? 'mt-3'
                : 'mt-5';
          return (
            <Fragment key={msg.id}>
              {showDivider ? (
                <div className={cn('flex justify-center py-1', idx > 0 && 'mt-4')}>
                  <span className="text-2xs text-muted select-none">
                    {formatTimeDivider(msg.timestampMs)}
                  </span>
                </div>
              ) : null}
              <BotMessageItem
                message={msg}
                defaultProcessOpen={carryOpenToMsgIdRef.current === msg.id}
                spacingClass={spacingClass}
              />
            </Fragment>
          );
        })}

        {liveProcess || thread.liveText ? (
          <div
            className={cn(
              'w-full max-w-[94%] space-y-1.5',
              thread.messages.length === 0
                ? ''
                : thread.messages.at(-1)?.role === 'assistant'
                  ? 'mt-3'
                  : 'mt-5',
            )}
          >
            {liveProcess ? (
              <BotProcessBlockView
                block={liveProcess}
                live
                onOpenChange={(open) => {
                  liveOpenRef.current = open;
                }}
              />
            ) : null}
            {thread.liveText ? <Markdown>{thread.liveText}</Markdown> : null}
          </div>
        ) : null}
      </ScrollArea>

      <AnimatePresence>
        {showJumpDown ? (
          <motion.button
            key="bot-jump-down"
            type="button"
            initial={{ opacity: 0, y: 8, scale: 0.9 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 8, scale: 0.9 }}
            transition={SPRING_SNAPPY}
            onClick={() => scrollToBottom(true)}
            aria-label="回到底部"
            className="absolute right-6 bottom-3 z-20 flex h-8 w-8 cursor-pointer items-center justify-center rounded-pill bg-floating text-secondary shadow-float transition-colors outline-none hover:text-primary"
          >
            <ArrowDownIcon className="h-3.5 w-3.5" />
          </motion.button>
        ) : null}
      </AnimatePresence>
    </div>
  );
}
