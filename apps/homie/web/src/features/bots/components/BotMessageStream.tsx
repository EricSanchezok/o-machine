import { AnimatePresence, motion } from 'motion/react';
import { Fragment, useCallback, useLayoutEffect, useRef, useState } from 'react';
import type {
  BotExecutionTrace,
  BotThreadMessage,
  BotThreadSnapshot,
  ChatPart,
} from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { useCopyFeedback } from '@/design/clipboard';
import { ArrowDownIcon, CheckIcon, CopyIcon } from '@/design/icons';
import { Markdown } from '@/design/Markdown';
import {
  formatTimeDivider,
  renderAttachmentPart,
  shouldShowTimeDivider,
} from '@/design/MessageAttachments';
import { ITEM_VARIANTS, SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { ScrollArea } from '@/design/primitives';
import { BotTurnStream } from '@/features/bots/components/BotTurnStream';

function extractText(parts: readonly ChatPart[]): string {
  return parts
    .filter((p): p is Extract<ChatPart, { type: 'text' }> => p.type === 'text')
    .map((p) => p.text)
    .join('\n\n')
    .trim();
}

function senderBadgeLabel(msg: BotThreadMessage): string | null {
  switch (msg.sender) {
    case 'operator':
      return null;
    case 'foreground':
      return '主脑派发';
    case 'bot':
      return msg.senderLabel ? `分身 · ${msg.senderLabel}` : '分身协作';
    case 'system':
      return msg.senderLabel ? `系统 · ${msg.senderLabel}` : '系统触发';
  }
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
      className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-sm text-muted opacity-0 transition-all outline-none group-hover:opacity-100 hover:bg-wash hover:text-primary"
    >
      {copied ? (
        <CheckIcon className="h-3.5 w-3.5 text-ok" />
      ) : (
        <CopyIcon className="h-3.5 w-3.5" />
      )}
    </button>
  );
}

function BotMessageItem({ message }: { message: BotThreadMessage }) {
  const copyableText = extractText(message.parts);

  if (message.role === 'user') {
    const badge = senderBadgeLabel(message);
    if (message.sender === 'operator') {
      return (
        <motion.div
          variants={ITEM_VARIANTS}
          initial={false}
          animate="animate"
          transition={SPRING_FLUID}
          className="group flex items-end justify-end gap-1.5"
        >
          <CopyTextButton text={copyableText} />
          <div className="max-w-[80%] space-y-2 rounded-lg rounded-br-sm bg-wash px-4 py-2.5 text-base leading-relaxed text-primary">
            {message.parts.map((part, idx) =>
              part.type === 'text' ? (
                // biome-ignore lint/suspicious/noArrayIndexKey: message parts are immutable positional segments
                <p key={`${message.id}-p-${idx}`} className="whitespace-pre-wrap break-words">
                  {part.text}
                </p>
              ) : (
                renderAttachmentPart(message.id, part)
              ),
            )}
          </div>
        </motion.div>
      );
    }

    return (
      <motion.div
        variants={ITEM_VARIANTS}
        initial={false}
        animate="animate"
        transition={SPRING_FLUID}
        className="group flex flex-col items-start gap-1"
      >
        {badge ? (
          <span className="rounded-pill bg-wash px-2 py-0.5 text-2xs font-medium text-muted">
            {badge}
          </span>
        ) : null}
        <div className="flex max-w-[88%] items-end gap-1.5">
          <div className="space-y-2 rounded-lg rounded-tl-sm bg-wash/70 px-3.5 py-2.5 text-sm leading-relaxed text-secondary">
            {message.parts.map((part, idx) =>
              part.type === 'text' ? (
                // biome-ignore lint/suspicious/noArrayIndexKey: message parts are immutable positional segments
                <p key={`${message.id}-p-${idx}`} className="whitespace-pre-wrap break-words">
                  {part.text}
                </p>
              ) : (
                renderAttachmentPart(message.id, part)
              ),
            )}
          </div>
          <CopyTextButton text={copyableText} />
        </div>
      </motion.div>
    );
  }

  const hasTrace = Boolean(
    message.trace &&
      (message.trace.steps.length > 0 ||
        message.trace.thinkingText.trim().length > 0 ||
        message.trace.lastError),
  );

  return (
    <motion.div
      variants={ITEM_VARIANTS}
      initial={false}
      animate="animate"
      transition={SPRING_FLUID}
      className="group flex flex-col items-start"
    >
      <div className="w-full max-w-[94%] space-y-1.5 py-0.5">
        {hasTrace && message.trace ? <BotTurnStream trace={message.trace} /> : null}

        {message.parts.length > 0 ? (
          <div className="space-y-2">
            {message.parts.map((part, idx) =>
              part.type === 'text' ? (
                // biome-ignore lint/suspicious/noArrayIndexKey: message parts are immutable positional segments
                <Markdown key={`${message.id}-p-${idx}`}>{part.text}</Markdown>
              ) : (
                renderAttachmentPart(message.id, part)
              ),
            )}
          </div>
        ) : null}

        {copyableText ? (
          <div className="flex items-center gap-1 pt-0.5">
            <CopyTextButton text={copyableText} />
          </div>
        ) : null}
      </div>
    </motion.div>
  );
}

export interface BotMessageStreamProps {
  thread: BotThreadSnapshot;
}

/**
 * Full-width transparent Codex/Claude-Code style execution stream for a specialist `Bot`:
 * renders chronological `Timeline::Bot` turns with collapsible thinking + two-level `BotToolTrace`
 * plus live streaming reasoning, tool invocations, and Markdown output.
 */
export function BotMessageStream({ thread }: BotMessageStreamProps) {
  const loadBotHistory = useHomieStore((s) => s.loadBotHistory);

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const nearBottomRef = useRef(true);
  const loadingOlderRef = useRef(false);
  const pendingPrependHeightRef = useRef<number | null>(null);
  const prevBotIdRef = useRef(thread.detail.id);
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
  }

  const isRunning = thread.detail.status === 'running';
  const effectiveLiveTrace: BotExecutionTrace | null =
    thread.liveTrace ??
    (isRunning && !thread.liveText
      ? {
          turnId: null,
          thinkingText: '',
          steps: [],
          activeCapability: null,
          lastError: null,
        }
      : null);

  const firstMsgId = thread.messages[0]?.id;
  const latestMsgId = thread.messages.at(-1)?.id;
  const liveStepCount = effectiveLiveTrace?.steps.length ?? 0;
  const liveThinkingLen = effectiveLiveTrace?.thinkingText.length ?? 0;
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
    liveStepCount,
    liveThinkingLen,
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
        viewportClassName="px-6 pt-4 pb-8 space-y-4"
      >
        {thread.messages.map((msg, idx) => {
          const prev = thread.messages[idx - 1];
          return (
            <Fragment key={msg.id}>
              {shouldShowTimeDivider(prev?.timestampMs, msg.timestampMs) ? (
                <div className="flex justify-center py-1">
                  <span className="text-2xs text-muted select-none">
                    {formatTimeDivider(msg.timestampMs)}
                  </span>
                </div>
              ) : null}
              <BotMessageItem message={msg} />
            </Fragment>
          );
        })}

        {effectiveLiveTrace || thread.liveText ? (
          <div className="w-full max-w-[94%] space-y-2 py-0.5">
            {effectiveLiveTrace ? <BotTurnStream trace={effectiveLiveTrace} live /> : null}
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
