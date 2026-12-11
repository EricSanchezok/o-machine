import { AnimatePresence, motion } from 'motion/react';
import {
  Fragment,
  type MouseEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import type { ChatMessage, ChatPart, StreamPreview } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { useCopyFeedback } from '@/design/clipboard';
import {
  ArrowDownIcon,
  CaretDownIcon,
  CaretRightIcon,
  CheckIcon,
  CopyIcon,
  FileIcon,
} from '@/design/icons';
import { Markdown } from '@/design/Markdown';
import { ITEM_VARIANTS, SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { ScrollArea } from '@/design/primitives';
import { ToolTrace } from '@/features/chat/ToolTrace';

const TIME_DIVIDER_GAP_MS = 15 * 60 * 1000;

function isSameCalendarDay(a: Date, b: Date): boolean {
  return (
    a.getFullYear() === b.getFullYear() &&
    a.getMonth() === b.getMonth() &&
    a.getDate() === b.getDate()
  );
}

function formatTimeDivider(timestampMs: number): string {
  const date = new Date(timestampMs);
  const now = new Date();
  const hh = String(date.getHours()).padStart(2, '0');
  const mm = String(date.getMinutes()).padStart(2, '0');
  const hm = `${hh}:${mm}`;

  if (isSameCalendarDay(date, now)) {
    return hm;
  }
  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  if (isSameCalendarDay(date, yesterday)) {
    return `昨天 ${hm}`;
  }
  if (date.getFullYear() === now.getFullYear()) {
    return `${date.getMonth() + 1}月${date.getDate()}日 ${hm}`;
  }
  return `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()} ${hm}`;
}

function shouldShowTimeDivider(prev: ChatMessage | undefined, current: ChatMessage): boolean {
  if (!prev) return false;
  if (current.timestampMs <= 0 || prev.timestampMs <= 0) return false;
  if (current.timestampMs - prev.timestampMs >= TIME_DIVIDER_GAP_MS) return true;
  return !isSameCalendarDay(new Date(prev.timestampMs), new Date(current.timestampMs));
}

function extractMessageText(message: ChatMessage): string {
  return message.parts
    .filter((p): p is Extract<ChatPart, { type: 'text' }> => p.type === 'text')
    .map((p) => p.text)
    .join('\n\n')
    .trim();
}

function handleExternalLinkClick(url: string, ev: MouseEvent<HTMLAnchorElement>) {
  if (isTauriRuntime() && /^https?:\/\//i.test(url)) {
    ev.preventDefault();
    void homieBridge.openExternalUrl(url);
  }
}

function renderAttachmentPart(msgId: string, part: Extract<ChatPart, { type: 'attachment' }>) {
  const isImage = part.mime.startsWith('image/') && Boolean(part.presignedUrl);
  if (isImage && part.presignedUrl) {
    const url = part.presignedUrl;
    return (
      <a
        key={`${msgId}-img-${part.blobId}`}
        href={url}
        target="_blank"
        rel="noreferrer"
        onClick={(ev) => handleExternalLinkClick(url, ev)}
        className="block overflow-hidden rounded-md shadow-float transition-opacity hover:opacity-90"
      >
        <img
          src={url}
          alt={part.name ?? 'attachment'}
          loading="lazy"
          className="max-h-56 max-w-full rounded-md object-cover"
        />
      </a>
    );
  }

  const label = part.name ?? part.blobId.slice(0, 14);
  const content = (
    <span className="inline-flex items-center gap-1.5 rounded-pill bg-wash px-3 py-1 text-xs text-secondary">
      <FileIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
      <span className="max-w-48 truncate">{label}</span>
    </span>
  );

  if (part.presignedUrl) {
    const url = part.presignedUrl;
    return (
      <a
        key={`${msgId}-file-${part.blobId}`}
        href={url}
        target="_blank"
        rel="noreferrer"
        onClick={(ev) => handleExternalLinkClick(url, ev)}
        className="inline-block transition-opacity hover:opacity-80"
      >
        {content}
      </a>
    );
  }

  return <span key={`${msgId}-file-${part.blobId}`}>{content}</span>;
}

function CopyTextButton({ text }: { text: string }) {
  const { copied, copy } = useCopyFeedback();

  if (!text) return null;

  return (
    <button
      type="button"
      aria-label="复制消息"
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

function MessageItem({
  message,
  animateEntrance,
}: {
  message: ChatMessage;
  animateEntrance: boolean;
}) {
  const motionInitial = animateEntrance ? 'initial' : false;
  const copyableText = extractMessageText(message);

  if (message.role === 'user') {
    return (
      <motion.div
        variants={ITEM_VARIANTS}
        initial={motionInitial}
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
          {message.pending ? <span className="block text-right text-2xs text-muted">…</span> : null}
        </div>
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
        variants={ITEM_VARIANTS}
        initial={motionInitial}
        animate="animate"
        transition={SPRING_FLUID}
        className="flex justify-center"
      >
        <span className="rounded-pill bg-wash px-3 py-1 text-2xs text-muted">{text}</span>
      </motion.div>
    );
  }

  return (
    <motion.div
      variants={ITEM_VARIANTS}
      initial={motionInitial}
      animate="animate"
      transition={SPRING_FLUID}
      className="group flex flex-col items-start"
    >
      <div className="w-full max-w-[94%] space-y-1.5 py-0.5">
        {message.tools.length > 0 ? <ToolTrace steps={message.tools} /> : null}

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

        <div className="flex items-center gap-2 pt-0.5">
          {message.interrupted ? <span className="text-2xs text-muted">已中止</span> : null}
          <CopyTextButton text={copyableText} />
        </div>
      </div>
    </motion.div>
  );
}

function LiveStreamBlock({ stream }: { stream: StreamPreview }) {
  const [thinkingOpen, setThinkingOpen] = useState(false);

  const hasSteps = stream.steps.length > 0;
  const hasThinking = stream.thinkingText.trim().length > 0;
  const statusLabel =
    stream.activeCapability === 'send'
      ? '回复中'
      : stream.activeCapability
        ? stream.activeCapability
        : '思考中';

  return (
    <motion.div
      variants={ITEM_VARIANTS}
      initial="initial"
      animate="animate"
      exit="exit"
      transition={SPRING_FLUID}
      className="w-full max-w-[94%] space-y-2 py-0.5"
    >
      {hasSteps ? <ToolTrace steps={stream.steps} live /> : null}

      {!hasSteps ||
      stream.activeCapability === 'send' ||
      !stream.steps.some((s) => s.status === 'running') ? (
        <div className="space-y-1.5">
          <button
            type="button"
            onClick={() => {
              if (hasThinking) setThinkingOpen((v) => !v);
            }}
            className="inline-flex cursor-pointer items-center gap-1.5 text-xs font-medium text-accent outline-none"
          >
            <span className="relative flex h-2 w-2 shrink-0">
              <span className="homie-pulse-ring absolute inline-flex h-full w-full rounded-pill bg-accent" />
              <span className="relative inline-flex h-2 w-2 rounded-pill bg-accent" />
            </span>
            <span className="font-mono">{statusLabel}</span>
            {hasThinking ? (
              thinkingOpen ? (
                <CaretDownIcon className="h-3 w-3 text-muted" />
              ) : (
                <CaretRightIcon className="h-3 w-3 text-muted" />
              )
            ) : null}
          </button>

          <AnimatePresence initial={false}>
            {thinkingOpen && hasThinking ? (
              <motion.div
                key="live-thinking"
                initial={{ opacity: 0, height: 0 }}
                animate={{ opacity: 1, height: 'auto' }}
                exit={{ opacity: 0, height: 0 }}
                transition={SPRING_FLUID}
                className="overflow-hidden"
              >
                <p className="homie-scroll max-h-40 overflow-y-auto rounded-sm bg-wash px-3 py-2 text-xs leading-relaxed whitespace-pre-wrap text-secondary">
                  {stream.thinkingText}
                </p>
              </motion.div>
            ) : null}
          </AnimatePresence>
        </div>
      ) : null}

      {stream.lastError ? (
        <p className="rounded-sm bg-err-wash px-3 py-1.5 text-xs text-err">{stream.lastError}</p>
      ) : null}
    </motion.div>
  );
}

export function MessageStream() {
  const hydrated = useHomieStore((s) => s.hydrated);
  const panelOpen = useHomieStore((s) => s.panelOpen);
  const activeMachine = useHomieStore((s) => s.machine.activeMachine);
  const messages = useHomieStore((s) => s.chat.messages);
  const stream = useHomieStore((s) => s.chat.stream);
  const hasMoreHistory = useHomieStore((s) => s.chat.hasMoreHistory);
  const oldestEventId = useHomieStore((s) => s.chat.oldestEventId);
  const loadHistory = useHomieStore((s) => s.loadHistory);

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const nearBottomRef = useRef(true);
  const loadingOlderRef = useRef(false);
  const pendingPrependHeightRef = useRef<number | null>(null);
  const prevMachineRef = useRef(activeMachine);
  const settledIdsRef = useRef<Set<string>>(new Set());
  const wasLiveVisibleRef = useRef(false);
  const [showJumpDown, setShowJumpDown] = useState(false);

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

  const showLiveBlock = stream.active && (!stream.silent || stream.lastError !== null);
  const firstMsgId = messages[0]?.id;
  const latestMsgId = messages.at(-1)?.id;
  const streamTick = stream.steps.length + stream.thinkingText.length;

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
  }, [activeMachine, firstMsgId, latestMsgId, showLiveBlock, streamTick, scrollToBottom]);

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
        viewportClassName="px-6 pt-4 pb-8 space-y-4"
      >
        {messages.map((msg, idx) => (
          <Fragment key={msg.id}>
            {shouldShowTimeDivider(messages[idx - 1], msg) ? (
              <div className="flex justify-center py-1">
                <span className="text-2xs text-muted select-none">
                  {formatTimeDivider(msg.timestampMs)}
                </span>
              </div>
            ) : null}
            <MessageItem
              message={msg}
              animateEntrance={liveVisible && !settledIdsRef.current.has(msg.id)}
            />
          </Fragment>
        ))}

        <AnimatePresence>
          {showLiveBlock ? <LiveStreamBlock key="live-stream" stream={stream} /> : null}
        </AnimatePresence>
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
