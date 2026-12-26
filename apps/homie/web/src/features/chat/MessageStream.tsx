import { AnimatePresence, motion } from 'motion/react';
import {
  Fragment,
  type ReactNode,
  type Ref,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type { ChatDeliveryState, ChatMessage, ChatMessageRole, ChatPart } from '@/bridge/generated';
import { selectActiveMachineName, useHomieStore } from '@/bridge/store';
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
  type AttachmentChatPart,
  formatTimeDivider,
  MessageAttachmentGroup,
  shouldShowTimeDivider,
} from '@/design/MessageAttachments';
import {
  INCOMING_BUBBLE_VARIANTS,
  ITEM_VARIANTS,
  OUTGOING_BUBBLE_VARIANTS,
  SPRING_BUBBLE,
  SPRING_FLUID,
  SPRING_SNAPPY,
  TYPING_BUBBLE_VARIANTS,
} from '@/design/motion';
import { ScrollArea } from '@/design/primitives';
import { formatMessageOrigin, UserMessageContent } from '@/design/UserMessageContent';
import { MessageAnswer } from '@/features/answers/MessageAnswer';

const MAX_QUOTE_PREVIEW_CHARS = 44;

type BubbleClusterPos = 'single' | 'first' | 'middle' | 'last';

export interface ChatReplyTarget {
  eventId: number;
  preview: string;
  role: ChatMessageRole;
  senderLabel: string;
}

function extractMessageText(message: ChatMessage): string {
  return message.parts
    .filter((p): p is Extract<ChatPart, { type: 'text' }> => p.type === 'text')
    .map((p) => p.text)
    .join('\n\n')
    .trim();
}

function stripMarkdownForPreview(raw: string): string {
  return raw
    .replace(/```[\s\S]*?```/g, '[代码]')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/^\s{0,3}#{1,6}\s+/gm, '')
    .replace(/^\s*[-*+]\s+/gm, '')
    .replace(/(\*\*|__|\*|_|~~)/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

function buildCompactQuotePreview(message: ChatMessage): string {
  const raw =
    extractMessageText(message) ||
    message.parts
      .filter((p): p is Extract<ChatPart, { type: 'attachment' }> => p.type === 'attachment')
      .map((p) => p.name ?? '[附件]')
      .join(' · ');
  const compact = stripMarkdownForPreview(raw);
  if (!compact) return '消息';
  return compact.length <= MAX_QUOTE_PREVIEW_CHARS
    ? compact
    : `${compact.slice(0, MAX_QUOTE_PREVIEW_CHARS - 1)}…`;
}

function formatBubbleTime(timestampMs: number): string {
  if (!timestampMs || timestampMs <= 0) return '';
  const date = new Date(timestampMs);
  const hh = String(date.getHours()).padStart(2, '0');
  const mm = String(date.getMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

function resolveQuoteSenderLabel(message: ChatMessage): string {
  if (message.role === 'assistant') return '对方';
  if (message.role === 'user') return formatMessageOrigin(message.origin) ?? '我';
  return '系统';
}

function originClusterKey(msg: ChatMessage): string {
  if (msg.role !== 'user' || !msg.origin) return '';
  return `${msg.origin.kind}:${msg.origin.label ?? ''}`;
}

function canClusterTogether(a: ChatMessage | undefined, b: ChatMessage | undefined): boolean {
  if (!a || !b) return false;
  if (a.role === 'system' || b.role === 'system') return false;
  if (a.role !== b.role) return false;
  if (shouldShowTimeDivider(a.timestampMs, b.timestampMs)) return false;
  if (a.role === 'user' && originClusterKey(a) !== originClusterKey(b)) return false;
  return true;
}

function resolveBubbleClusterPos(
  prev: ChatMessage | undefined,
  curr: ChatMessage,
  next: ChatMessage | undefined,
): BubbleClusterPos {
  const joinsPrev = canClusterTogether(prev, curr);
  const joinsNext = canClusterTogether(curr, next);
  if (joinsPrev && joinsNext) return 'middle';
  if (joinsPrev) return 'last';
  if (joinsNext) return 'first';
  return 'single';
}

function incomingCornerClass(pos: BubbleClusterPos): string {
  switch (pos) {
    case 'single':
      return 'rounded-md rounded-bl-[4px]';
    case 'first':
      return 'rounded-md rounded-bl-[5px]';
    case 'middle':
      return 'rounded-md rounded-l-[5px]';
    case 'last':
      return 'rounded-md rounded-tl-[5px] rounded-bl-[4px]';
  }
}

function outgoingCornerClass(pos: BubbleClusterPos): string {
  switch (pos) {
    case 'single':
      return 'rounded-md rounded-br-[4px]';
    case 'first':
      return 'rounded-md rounded-br-[5px]';
    case 'middle':
      return 'rounded-md rounded-r-[5px]';
    case 'last':
      return 'rounded-md rounded-tr-[5px] rounded-br-[4px]';
  }
}

function MessageHoverActions({
  message,
  copyableText,
  onReply,
}: {
  message: ChatMessage;
  copyableText: string;
  onReply: (target: ChatReplyTarget) => void;
}) {
  const { copied, copy } = useCopyFeedback();

  return (
    <div className="flex shrink-0 items-center gap-0.5">
      {message.eventId !== null ? (
        <motion.button
          type="button"
          whileTap={{ scale: 0.86 }}
          transition={SPRING_SNAPPY}
          aria-label="引用回复"
          title="回复"
          onClick={() => {
            if (message.eventId === null) return;
            onReply({
              eventId: message.eventId,
              preview: buildCompactQuotePreview(message),
              role: message.role,
              senderLabel: resolveQuoteSenderLabel(message),
            });
          }}
          className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-wash hover:text-primary"
        >
          <ReplyIcon className="h-3.5 w-3.5" />
        </motion.button>
      ) : null}
      {copyableText ? (
        <motion.button
          type="button"
          whileTap={{ scale: 0.86 }}
          transition={SPRING_SNAPPY}
          aria-label="复制消息"
          title="复制"
          onClick={() => void copy(copyableText)}
          className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-wash hover:text-primary"
        >
          <AnimatePresence mode="wait" initial={false}>
            {copied ? (
              <motion.span
                key="copied"
                initial={{ scale: 0.65, opacity: 0 }}
                animate={{ scale: 1, opacity: 1 }}
                exit={{ scale: 0.65, opacity: 0 }}
                transition={SPRING_SNAPPY}
                className="flex items-center justify-center"
              >
                <CheckIcon className="h-3.5 w-3.5 text-ok" />
              </motion.span>
            ) : (
              <motion.span
                key="copy"
                initial={{ scale: 0.8, opacity: 0 }}
                animate={{ scale: 1, opacity: 1 }}
                exit={{ scale: 0.8, opacity: 0 }}
                transition={{ duration: 0.1 }}
                className="flex items-center justify-center"
              >
                <CopyIcon className="h-3.5 w-3.5" />
              </motion.span>
            )}
          </AnimatePresence>
        </motion.button>
      ) : null}
    </div>
  );
}

function ReplyQuoteBlock({
  replyTo,
  referencedMessage,
  onJumpTo,
}: {
  replyTo: number;
  referencedMessage: ChatMessage | undefined;
  onJumpTo: (eventId: number) => void;
}) {
  const clickable = referencedMessage !== undefined;
  const sender = referencedMessage ? resolveQuoteSenderLabel(referencedMessage) : null;
  const preview = referencedMessage ? buildCompactQuotePreview(referencedMessage) : '较早的消息';

  return (
    <motion.button
      type="button"
      disabled={!clickable}
      whileTap={clickable ? { scale: 0.985 } : undefined}
      transition={SPRING_SNAPPY}
      onClick={() => {
        if (clickable) onJumpTo(replyTo);
      }}
      className={cn(
        'inline-flex max-w-full items-center gap-1.5 rounded-[8px] px-2 py-1 text-left text-2xs leading-snug transition-colors outline-none',
        clickable
          ? 'cursor-pointer homie-bubble-quote-interactive'
          : 'cursor-default homie-bubble-quote',
      )}
    >
      <ReplyIcon className="h-3 w-3 shrink-0 text-muted/75" />
      {sender ? <span className="shrink-0 font-medium text-muted">{sender}</span> : null}
      <span className={cn('min-w-0 truncate', sender ? 'text-secondary' : 'text-muted')}>
        {preview}
      </span>
    </motion.button>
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
  timestamp,
  onReply,
  onCancelTurn,
}: {
  message: ChatMessage;
  copyableText: string;
  timestamp: string;
  onReply: (target: ChatReplyTarget) => void;
  onCancelTurn: (turnId: number) => void;
}) {
  const receiptLabel = deliveryReceiptLabel(message.delivery);
  const processingTurnId = message.delivery.state === 'processing' ? message.delivery.turnId : null;

  return (
    <div className="relative flex min-w-10 shrink-0 items-center justify-end pb-0.5">
      <div className="pointer-events-none flex translate-x-1 items-center gap-1 opacity-0 transition-[opacity,transform] duration-150 group-hover:pointer-events-auto group-hover:translate-x-0 group-hover:opacity-100">
        {timestamp ? (
          <span className="mr-0.5 whitespace-nowrap text-2xs leading-none tabular-nums text-muted/65 select-none">
            {timestamp}
          </span>
        ) : null}
        {processingTurnId !== null ? (
          <motion.button
            type="button"
            whileTap={{ scale: 0.86 }}
            transition={SPRING_SNAPPY}
            aria-label="取消这条处理"
            title="取消"
            onClick={() => onCancelTurn(processingTurnId)}
            className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-err-wash hover:text-err"
          >
            <CloseIcon className="h-3 w-3" />
          </motion.button>
        ) : null}
        <MessageHoverActions message={message} copyableText={copyableText} onReply={onReply} />
      </div>

      <span className="pointer-events-none absolute right-0 bottom-1 transition-opacity duration-150 group-hover:opacity-0">
        <AnimatePresence mode="wait" initial={false}>
          {receiptLabel ? (
            <motion.span
              key={receiptLabel}
              initial={{ opacity: 0, y: 2 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -2 }}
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

function AssistantMessageBubble({
  msgId,
  parts,
  bubbleRadiusClassName,
  quoteHeader,
  highlighted,
}: {
  msgId: string;
  parts: readonly ChatPart[];
  bubbleRadiusClassName: string;
  quoteHeader?: ReactNode;
  highlighted: boolean;
}) {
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
    <div className="flex min-w-0 max-w-[min(80%,calc(100%-96px))] flex-col items-start gap-1.5">
      {texts.length === 0 && quoteHeader ? (
        <motion.div
          animate={highlighted ? { scale: [1, 1.022, 1] } : { scale: 1 }}
          transition={jumpTransition}
          className={cn(
            'max-w-full px-2.5 py-1.5 homie-bubble-incoming',
            bubbleRadiusClassName,
            highlighted && 'homie-bubble-jump-highlight',
          )}
        >
          {quoteHeader}
        </motion.div>
      ) : null}

      {texts.length > 0 ? (
        <motion.div
          animate={highlighted ? { scale: [1, 1.022, 1] } : { scale: 1 }}
          transition={jumpTransition}
          className={cn(
            'min-w-0 max-w-full px-3.5 py-2 homie-bubble-incoming',
            bubbleRadiusClassName,
            highlighted && 'homie-bubble-jump-highlight',
          )}
        >
          {quoteHeader ? <div className="mb-1.5">{quoteHeader}</div> : null}
          <div className="min-w-0 space-y-2">
            {texts.map((text, idx) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: immutable positional text segments within one message
              <Markdown key={`${msgId}-t-${idx}`}>{text}</Markdown>
            ))}
          </div>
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
          <MessageAttachmentGroup msgId={msgId} parts={attachments} align="start" />
        </motion.div>
      ) : null}
    </div>
  );
}

function MessageItem({
  message,
  clusterPos,
  referencedMessage,
  highlighted,
  animateEntrance,
  spacingClass,
  onReply,
  onJumpTo,
  onCancelTurn,
}: {
  message: ChatMessage;
  clusterPos: BubbleClusterPos;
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
  const bubbleTime = formatBubbleTime(message.timestampMs);

  if (message.role === 'user') {
    const showOriginLabel = clusterPos === 'single' || clusterPos === 'first';
    const originLabel = showOriginLabel ? formatMessageOrigin(message.origin) : null;
    const quoteHeader =
      message.replyTo !== null ? (
        <ReplyQuoteBlock
          replyTo={message.replyTo}
          referencedMessage={referencedMessage}
          onJumpTo={onJumpTo}
        />
      ) : null;

    return (
      <motion.div
        data-event-id={message.eventId ?? undefined}
        variants={OUTGOING_BUBBLE_VARIANTS}
        initial={motionInitial}
        animate="animate"
        transition={SPRING_BUBBLE}
        style={{ transformOrigin: 'bottom right' }}
        className={cn('group flex flex-col items-end gap-1', spacingClass)}
      >
        {originLabel ? (
          <span className="pr-1 text-2xs leading-none text-muted select-none">{originLabel}</span>
        ) : null}

        <div className="flex w-full max-w-full items-end justify-end gap-1.5">
          <UserBubbleSideSlot
            message={message}
            copyableText={copyableText}
            timestamp={bubbleTime}
            onReply={onReply}
            onCancelTurn={onCancelTurn}
          />
          <UserMessageContent
            msgId={message.id}
            parts={message.parts}
            forceExpanded={highlighted}
            surfaceClassName="homie-bubble-outgoing"
            bubbleRadiusClassName={outgoingCornerClass(clusterPos)}
            quoteHeader={quoteHeader}
            highlighted={highlighted}
          />
        </div>

        <MessageAnswer message={message} />
        {message.delivery.state === 'failed' ? (
          <div className="inline-flex max-w-[80%] items-center gap-1 pr-1 text-2xs text-err">
            <WarningIcon className="h-3 w-3 shrink-0" />
            <span className="truncate">
              {formatBridgeError(message.delivery.message, '这条消息没能发出，请检查连接。')}
            </span>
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

  const quoteHeader =
    message.replyTo !== null ? (
      <ReplyQuoteBlock
        replyTo={message.replyTo}
        referencedMessage={referencedMessage}
        onJumpTo={onJumpTo}
      />
    ) : null;

  return (
    <motion.div
      data-event-id={message.eventId ?? undefined}
      variants={INCOMING_BUBBLE_VARIANTS}
      initial={motionInitial}
      animate="animate"
      transition={SPRING_BUBBLE}
      style={{ transformOrigin: 'bottom left' }}
      className={cn('group flex flex-col items-start', spacingClass)}
    >
      <div className="flex w-full max-w-full items-end gap-1.5">
        <AssistantMessageBubble
          msgId={message.id}
          parts={message.parts}
          bubbleRadiusClassName={incomingCornerClass(clusterPos)}
          quoteHeader={quoteHeader}
          highlighted={highlighted}
        />
        {message.eventId !== null || copyableText || bubbleTime ? (
          <div className="pointer-events-none flex shrink-0 -translate-x-1 items-center gap-1 pb-0.5 opacity-0 transition-[opacity,transform] duration-150 group-hover:pointer-events-auto group-hover:translate-x-0 group-hover:opacity-100">
            <MessageHoverActions message={message} copyableText={copyableText} onReply={onReply} />
            {bubbleTime ? (
              <span className="ml-0.5 whitespace-nowrap text-2xs leading-none tabular-nums text-muted/65 select-none">
                {bubbleTime}
              </span>
            ) : null}
          </div>
        ) : null}
      </div>

      <MessageAnswer message={message} />
      {message.interrupted ? (
        <span className="mt-1 block pl-1 text-2xs text-muted select-none">已中止</span>
      ) : null}
    </motion.div>
  );
}

function TypingDotsBubble({
  followsAssistant,
  spacingClass,
}: {
  followsAssistant: boolean;
  spacingClass?: string;
}) {
  return (
    <motion.div
      variants={TYPING_BUBBLE_VARIANTS}
      initial="initial"
      animate="animate"
      exit="exit"
      transition={SPRING_BUBBLE}
      style={{ transformOrigin: 'bottom left' }}
      aria-label="对方正在思考"
      className={cn(
        'inline-flex items-center gap-1.5 px-3 py-2 homie-bubble-incoming',
        followsAssistant
          ? 'rounded-md rounded-tl-[5px] rounded-bl-[4px]'
          : 'rounded-md rounded-bl-[4px]',
        spacingClass,
      )}
    >
      <span
        className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-muted"
        style={{ animationDelay: '0ms' }}
      />
      <span
        className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-muted"
        style={{ animationDelay: '150ms' }}
      />
      <span
        className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-muted"
        style={{ animationDelay: '300ms' }}
      />
    </motion.div>
  );
}

export interface MessageStreamHandle {
  locate: (eventId: number) => boolean;
}

export interface MessageStreamProps {
  ref?: Ref<MessageStreamHandle>;
  onReply: (target: ChatReplyTarget) => void;
}

export function MessageStream({ onReply, ref }: MessageStreamProps) {
  const hydrated = useHomieStore((s) => s.hydrated);
  const panelFrontmost = useHomieStore((s) => s.panelFrontmost);
  const activeMachineName = useHomieStore(selectActiveMachineName);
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
  const prevMachineRef = useRef(activeMachineName);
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

  const liveVisible = hydrated && panelFrontmost;
  if (prevMachineRef.current !== activeMachineName) {
    prevMachineRef.current = activeMachineName;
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
    if (!container) return false;
    const targetEl = container.querySelector<HTMLElement>(`[data-event-id="${eventId}"]`);
    if (!targetEl) return false;
    targetEl.scrollIntoView({ behavior: 'smooth', block: 'center' });
    setHighlightedEventId(null);
    requestAnimationFrame(() => {
      setHighlightedEventId(eventId);
    });
    if (highlightTimerRef.current !== null) {
      window.clearTimeout(highlightTimerRef.current);
    }
    highlightTimerRef.current = window.setTimeout(() => {
      highlightTimerRef.current = null;
      setHighlightedEventId(null);
    }, 1300);
    return true;
  }, []);

  useImperativeHandle(ref, () => ({ locate: handleJumpTo }), [handleJumpTo]);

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
  const lastIsAssistant = messages.at(-1)?.role === 'assistant';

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
  }, [
    activeMachineName,
    firstMsgId,
    latestMsgId,
    showTypingDots,
    activity.lastError,
    scrollToBottom,
  ]);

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
          const next = messages[idx + 1];
          const showDivider = shouldShowTimeDivider(prev?.timestampMs, msg.timestampMs);
          const clusterPos = resolveBubbleClusterPos(prev, msg, next);
          const joinsPrev = clusterPos === 'middle' || clusterPos === 'last';
          const spacingClass = showDivider
            ? 'mt-2'
            : idx === 0
              ? ''
              : joinsPrev
                ? 'mt-1.5'
                : prev?.role === msg.role
                  ? 'mt-3'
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
                clusterPos={clusterPos}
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
              followsAssistant={lastIsAssistant}
              spacingClass={messages.length === 0 ? '' : lastIsAssistant ? 'mt-1.5' : 'mt-4'}
            />
          ) : null}
        </AnimatePresence>

        {activity.lastError ? (
          <p className="mt-3 inline-flex items-center gap-1.5 rounded-sm bg-err-wash px-3 py-1.5 text-xs text-err">
            <WarningIcon className="h-3.5 w-3.5 shrink-0" />
            <span>{formatBridgeError(activity.lastError, '暂时无法回复，请稍后再试。')}</span>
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
