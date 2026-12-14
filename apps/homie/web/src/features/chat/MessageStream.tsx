import { AnimatePresence, motion } from 'motion/react';
import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type { ChatDeliveryState, ChatMessage, ChatMessageRole, ChatPart } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { useCopyFeedback } from '@/design/clipboard';
import { cn } from '@/design/cn';
import {
  ArrowDownIcon,
  CheckIcon,
  CloseIcon,
  CopyIcon,
  ReplyIcon,
  WarningIcon,
} from '@/design/icons';
import { Markdown } from '@/design/Markdown';
import {
  formatTimeDivider,
  renderAttachmentPart,
  shouldShowTimeDivider,
} from '@/design/MessageAttachments';
import { ITEM_VARIANTS, SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { ScrollArea } from '@/design/primitives';
import { formatMessageOrigin, UserMessageContent } from '@/design/UserMessageContent';

const MAX_QUOTE_PREVIEW_CHARS = 72;

export interface ChatReplyTarget {
  eventId: number;
  preview: string;
  role: ChatMessageRole;
}

function extractMessageText(message: ChatMessage): string {
  return message.parts
    .filter((p): p is Extract<ChatPart, { type: 'text' }> => p.type === 'text')
    .map((p) => p.text)
    .join('\n\n')
    .trim();
}

function buildCompactQuotePreview(message: ChatMessage): string {
  const raw =
    extractMessageText(message) ||
    message.parts
      .filter((p): p is Extract<ChatPart, { type: 'attachment' }> => p.type === 'attachment')
      .map((p) => p.name ?? '[附件]')
      .join(' · ');
  const compact = raw.replace(/\s+/g, ' ').trim();
  if (!compact) return '消息';
  return compact.length <= MAX_QUOTE_PREVIEW_CHARS
    ? compact
    : `${compact.slice(0, MAX_QUOTE_PREVIEW_CHARS - 1)}…`;
}

function MessageHoverActions({
  message,
  copyableText,
  onReply,
  visible = false,
}: {
  message: ChatMessage;
  copyableText: string;
  onReply: (target: ChatReplyTarget) => void;
  visible?: boolean;
}) {
  const { copied, copy } = useCopyFeedback();

  return (
    <div
      className={cn(
        'flex shrink-0 items-center gap-0.5',
        !visible &&
          'pointer-events-none opacity-0 transition-opacity group-hover:pointer-events-auto group-hover:opacity-100',
      )}
    >
      {message.eventId !== null ? (
        <button
          type="button"
          aria-label="引用回复"
          title="回复"
          onClick={() => {
            if (message.eventId === null) return;
            onReply({
              eventId: message.eventId,
              preview: buildCompactQuotePreview(message),
              role: message.role,
            });
          }}
          className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-wash hover:text-primary"
        >
          <ReplyIcon className="h-3.5 w-3.5" />
        </button>
      ) : null}
      {copyableText ? (
        <button
          type="button"
          aria-label="复制消息"
          title="复制"
          onClick={() => void copy(copyableText)}
          className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-wash hover:text-primary"
        >
          {copied ? (
            <CheckIcon className="h-3.5 w-3.5 text-ok" />
          ) : (
            <CopyIcon className="h-3.5 w-3.5" />
          )}
        </button>
      ) : null}
    </div>
  );
}

function ReplyQuoteStrip({
  replyTo,
  referencedMessage,
  alignRight = false,
  onJumpTo,
}: {
  replyTo: number;
  referencedMessage: ChatMessage | undefined;
  alignRight?: boolean;
  onJumpTo: (eventId: number) => void;
}) {
  const preview = referencedMessage ? buildCompactQuotePreview(referencedMessage) : '较早的消息';
  const clickable = referencedMessage !== undefined;

  return (
    <button
      type="button"
      disabled={!clickable}
      onClick={() => {
        if (clickable) onJumpTo(replyTo);
      }}
      className={cn(
        'flex max-w-full items-center gap-1.5 border-l-2 border-accent/45 pl-2 text-left text-2xs text-muted transition-colors outline-none',
        clickable ? 'cursor-pointer hover:text-secondary' : 'cursor-default',
        alignRight && 'self-end',
      )}
    >
      <span className="truncate">{preview}</span>
    </button>
  );
}

function deliveryReceiptLabel(delivery: ChatDeliveryState): string | null {
  switch (delivery.state) {
    case 'sending':
      return '发送中';
    case 'delivered':
      return '已送达';
    case 'processing':
      return '已读';
    case 'settled':
    case 'failed':
      return null;
  }
}

function UserBubbleSideSlot({
  message,
  copyableText,
  onReply,
  onCancelTurn,
}: {
  message: ChatMessage;
  copyableText: string;
  onReply: (target: ChatReplyTarget) => void;
  onCancelTurn: (turnId: number) => void;
}) {
  const receiptLabel = deliveryReceiptLabel(message.delivery);
  const processingTurnId = message.delivery.state === 'processing' ? message.delivery.turnId : null;

  return (
    <div className="relative flex min-w-10 shrink-0 items-center justify-end pb-0.5">
      <div className="pointer-events-none flex items-center gap-0.5 opacity-0 transition-opacity duration-150 group-hover:pointer-events-auto group-hover:opacity-100">
        {processingTurnId !== null ? (
          <button
            type="button"
            aria-label="取消这条处理"
            title="取消"
            onClick={() => onCancelTurn(processingTurnId)}
            className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-err-wash hover:text-err"
          >
            <CloseIcon className="h-3 w-3" />
          </button>
        ) : null}
        <MessageHoverActions
          message={message}
          copyableText={copyableText}
          onReply={onReply}
          visible
        />
      </div>

      <span className="pointer-events-none absolute right-0 bottom-1 transition-opacity duration-150 group-hover:opacity-0">
        <AnimatePresence mode="wait" initial={false}>
          {receiptLabel ? (
            <motion.span
              key={receiptLabel}
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              exit={{ opacity: 0 }}
              transition={{ duration: 0.14 }}
              className="block whitespace-nowrap text-2xs leading-none text-muted/60 select-none"
            >
              {receiptLabel}
            </motion.span>
          ) : null}
        </AnimatePresence>
      </span>
    </div>
  );
}

function MessageItem({
  message,
  prevEventId,
  referencedMessage,
  highlighted,
  animateEntrance,
  spacingClass,
  onReply,
  onJumpTo,
  onCancelTurn,
}: {
  message: ChatMessage;
  prevEventId: number | null;
  referencedMessage: ChatMessage | undefined;
  highlighted: boolean;
  animateEntrance: boolean;
  spacingClass?: string;
  onReply: (target: ChatReplyTarget) => void;
  onJumpTo: (eventId: number) => void;
  onCancelTurn: (turnId: number) => void;
}) {
  const motionInitial = animateEntrance ? 'initial' : false;
  const copyableText = extractMessageText(message);
  // Hide redundant quotes when replying to the immediately preceding message (85% sequential chat).
  const showQuote = message.replyTo !== null && message.replyTo !== prevEventId;

  if (message.role === 'user') {
    const originLabel = formatMessageOrigin(message.origin);
    return (
      <motion.div
        data-event-id={message.eventId ?? undefined}
        variants={ITEM_VARIANTS}
        initial={motionInitial}
        animate="animate"
        transition={SPRING_FLUID}
        className={cn(
          'group flex flex-col items-end gap-1 rounded-lg transition-colors duration-300',
          spacingClass,
          highlighted && 'bg-accent-wash px-2 py-1.5',
        )}
      >
        {originLabel ? (
          <span className="pr-0.5 text-2xs leading-none text-muted select-none">{originLabel}</span>
        ) : null}

        {showQuote && message.replyTo !== null ? (
          <ReplyQuoteStrip
            replyTo={message.replyTo}
            referencedMessage={referencedMessage}
            alignRight
            onJumpTo={onJumpTo}
          />
        ) : null}

        <div className="flex max-w-full items-end justify-end gap-1.5">
          <UserBubbleSideSlot
            message={message}
            copyableText={copyableText}
            onReply={onReply}
            onCancelTurn={onCancelTurn}
          />
          <UserMessageContent
            msgId={message.id}
            parts={message.parts}
            forceExpanded={highlighted}
          />
        </div>

        {message.delivery.state === 'failed' ? (
          <div className="inline-flex max-w-[80%] items-center gap-1 text-2xs text-err">
            <WarningIcon className="h-3 w-3 shrink-0" />
            <span className="truncate">{message.delivery.message}</span>
          </div>
        ) : null}
      </motion.div>
    );
  }

  if (message.role === 'system') {
    const text = message.parts
      .filter((p): p is Extract<ChatPart, { type: 'text' }> => p.type === 'text')
      .map((p) => p.text)
      .join(' ');
    return (
      <motion.div
        data-event-id={message.eventId ?? undefined}
        variants={ITEM_VARIANTS}
        initial={motionInitial}
        animate="animate"
        transition={SPRING_FLUID}
        className={cn('flex justify-center', spacingClass)}
      >
        <span className="rounded-pill bg-wash px-3 py-1 text-2xs text-muted">{text}</span>
      </motion.div>
    );
  }

  return (
    <motion.div
      data-event-id={message.eventId ?? undefined}
      variants={ITEM_VARIANTS}
      initial={motionInitial}
      animate="animate"
      transition={SPRING_FLUID}
      className={cn(
        'group flex flex-col items-start rounded-lg transition-colors duration-300',
        spacingClass,
        highlighted && 'bg-accent-wash px-2 py-1.5',
      )}
    >
      <div className="w-full space-y-1.5">
        {showQuote && message.replyTo !== null ? (
          <div className="max-w-[94%]">
            <ReplyQuoteStrip
              replyTo={message.replyTo}
              referencedMessage={referencedMessage}
              onJumpTo={onJumpTo}
            />
          </div>
        ) : null}

        <div className="flex max-w-full items-end gap-1.5">
          <div
            className={cn(
              'min-w-0 space-y-2',
              message.eventId !== null || copyableText ? 'max-w-[calc(100%-58px)]' : 'max-w-[94%]',
            )}
          >
            {message.parts.map((part, idx) =>
              part.type === 'text' ? (
                // biome-ignore lint/suspicious/noArrayIndexKey: message parts are immutable positional segments
                <Markdown key={`${message.id}-p-${idx}`}>{part.text}</Markdown>
              ) : (
                renderAttachmentPart(message.id, part)
              ),
            )}
          </div>
          {message.eventId !== null || copyableText ? (
            <div className="shrink-0 pb-0.5">
              <MessageHoverActions
                message={message}
                copyableText={copyableText}
                onReply={onReply}
              />
            </div>
          ) : null}
        </div>

        {message.interrupted ? <span className="block text-2xs text-muted">已中止</span> : null}
      </div>
    </motion.div>
  );
}

function TypingDotsBubble({ spacingClass }: { spacingClass?: string }) {
  return (
    <motion.div
      variants={ITEM_VARIANTS}
      initial="initial"
      animate="animate"
      exit="exit"
      transition={SPRING_FLUID}
      aria-label="对方正在思考"
      className={cn('inline-flex items-center gap-1 rounded-pill bg-wash px-3 py-2', spacingClass)}
    >
      <span
        className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-muted"
        style={{ animationDelay: '0ms' }}
      />
      <span
        className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-muted"
        style={{ animationDelay: '160ms' }}
      />
      <span
        className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-muted"
        style={{ animationDelay: '320ms' }}
      />
    </motion.div>
  );
}

export interface MessageStreamProps {
  onReply: (target: ChatReplyTarget) => void;
}

export function MessageStream({ onReply }: MessageStreamProps) {
  const hydrated = useHomieStore((s) => s.hydrated);
  const panelOpen = useHomieStore((s) => s.panelOpen);
  const activeMachine = useHomieStore((s) => s.machine.activeMachine);
  const messages = useHomieStore((s) => s.chat.messages);
  const activity = useHomieStore((s) => s.chat.activity);
  const hasMoreHistory = useHomieStore((s) => s.chat.hasMoreHistory);
  const oldestEventId = useHomieStore((s) => s.chat.oldestEventId);
  const loadHistory = useHomieStore((s) => s.loadHistory);
  const cancelTurn = useHomieStore((s) => s.cancelTurn);

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const nearBottomRef = useRef(true);
  const loadingOlderRef = useRef(false);
  const pendingPrependHeightRef = useRef<number | null>(null);
  const prevMachineRef = useRef(activeMachine);
  const settledIdsRef = useRef<Set<string>>(new Set());
  const wasLiveVisibleRef = useRef(false);
  const highlightTimerRef = useRef<number | null>(null);
  const [showJumpDown, setShowJumpDown] = useState(false);
  const [highlightedEventId, setHighlightedEventId] = useState<number | null>(null);

  const messagesByEventId = useMemo(() => {
    const map = new Map<number, ChatMessage>();
    for (const msg of messages) {
      if (msg.eventId !== null) {
        map.set(msg.eventId, msg);
      }
    }
    return map;
  }, [messages]);

  const liveVisible = hydrated && panelOpen;
  if (prevMachineRef.current !== activeMachine) {
    prevMachineRef.current = activeMachine;
    settledIdsRef.current = new Set(messages.map((m) => m.id));
    nearBottomRef.current = true;
    pendingPrependHeightRef.current = null;
  } else if (
    !liveVisible ||
    !wasLiveVisibleRef.current ||
    pendingPrependHeightRef.current !== null
  ) {
    for (const msg of messages) {
      settledIdsRef.current.add(msg.id);
    }
  }

  useEffect(() => {
    for (const msg of messages) {
      settledIdsRef.current.add(msg.id);
    }
    wasLiveVisibleRef.current = liveVisible;
  }, [liveVisible, messages]);

  useEffect(() => {
    return () => {
      if (highlightTimerRef.current !== null) {
        window.clearTimeout(highlightTimerRef.current);
      }
    };
  }, []);

  const handleJumpTo = useCallback((eventId: number) => {
    const container = viewportRef.current;
    if (!container) return;
    const targetEl = container.querySelector<HTMLElement>(`[data-event-id="${eventId}"]`);
    if (!targetEl) return;
    targetEl.scrollIntoView({ behavior: 'smooth', block: 'center' });
    setHighlightedEventId(eventId);
    if (highlightTimerRef.current !== null) {
      window.clearTimeout(highlightTimerRef.current);
    }
    highlightTimerRef.current = window.setTimeout(() => {
      highlightTimerRef.current = null;
      setHighlightedEventId(null);
    }, 1400);
  }, []);

  const handleCancelSingleTurn = useCallback(
    (turnId: number) => {
      void cancelTurn(turnId).catch((err) => toast.error(formatBridgeError(err)));
    },
    [cancelTurn],
  );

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

  const showTypingDots = activity.activeCount > 0;
  const firstMsgId = messages[0]?.id;
  const latestMsgId = messages.at(-1)?.id;

  // biome-ignore lint/correctness/useExhaustiveDependencies: pre-paint scroll anchoring on prepend, machine switch, and live tail growth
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
  }, [activeMachine, firstMsgId, latestMsgId, showTypingDots, activity.lastError, scrollToBottom]);

  const handleScroll = useCallback(() => {
    const el = viewportRef.current;
    if (!el || el.clientHeight === 0) return;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    const isNear = distFromBottom < 72;
    nearBottomRef.current = isNear;
    setShowJumpDown(!isNear && messages.length > 0);

    if (
      el.scrollHeight > el.clientHeight + 24 &&
      el.scrollTop < 28 &&
      hasMoreHistory &&
      !loadingOlderRef.current
    ) {
      loadingOlderRef.current = true;
      const prevFirstId = messages[0]?.id;
      pendingPrependHeightRef.current = el.scrollHeight;
      void loadHistory({ beforeId: oldestEventId, limit: 50 })
        .then(() => {
          if (useHomieStore.getState().chat.messages[0]?.id === prevFirstId) {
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
  }, [hasMoreHistory, loadHistory, messages, oldestEventId]);

  return (
    <div className="relative min-h-0 flex-1">
      <ScrollArea
        feathered
        viewportRef={viewportRef}
        onScroll={handleScroll}
        className="h-full"
        viewportClassName="px-6 pt-4 pb-8"
      >
        {messages.map((msg, idx) => {
          const prev = messages[idx - 1];
          const showDivider = shouldShowTimeDivider(prev?.timestampMs, msg.timestampMs);
          const spacingClass = showDivider
            ? 'mt-2'
            : idx === 0
              ? ''
              : prev?.role === msg.role
                ? 'mt-2.5'
                : 'mt-4';
          const referencedMessage =
            msg.replyTo !== null ? messagesByEventId.get(msg.replyTo) : undefined;
          return (
            <Fragment key={msg.id}>
              {showDivider ? (
                <div className={cn('flex justify-center py-1', idx > 0 && 'mt-4')}>
                  <span className="text-2xs text-muted select-none">
                    {formatTimeDivider(msg.timestampMs)}
                  </span>
                </div>
              ) : null}
              <MessageItem
                message={msg}
                prevEventId={prev?.eventId ?? null}
                referencedMessage={referencedMessage}
                highlighted={msg.eventId !== null && highlightedEventId === msg.eventId}
                animateEntrance={liveVisible && !settledIdsRef.current.has(msg.id)}
                spacingClass={spacingClass}
                onReply={onReply}
                onJumpTo={handleJumpTo}
                onCancelTurn={handleCancelSingleTurn}
              />
            </Fragment>
          );
        })}

        <AnimatePresence>
          {showTypingDots ? (
            <TypingDotsBubble
              key="im-typing"
              spacingClass={
                messages.length === 0
                  ? ''
                  : messages.at(-1)?.role === 'assistant'
                    ? 'mt-2.5'
                    : 'mt-4'
              }
            />
          ) : null}
        </AnimatePresence>

        {activity.lastError ? (
          <p className="mt-3 inline-flex items-center gap-1.5 rounded-sm bg-err-wash px-3 py-1.5 text-xs text-err">
            <WarningIcon className="h-3.5 w-3.5 shrink-0" />
            <span>{activity.lastError}</span>
          </p>
        ) : null}
      </ScrollArea>

      <AnimatePresence>
        {showJumpDown ? (
          <motion.button
            key="jump-down"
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
