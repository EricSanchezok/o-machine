import { AnimatePresence, motion } from 'motion/react';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Streamdown } from 'streamdown';
import type { ChatMessage, ChatPart, StreamPreview } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { ArrowDownIcon, CaretDownIcon, CaretRightIcon, FileIcon } from '@/design/icons';
import { ITEM_VARIANTS, SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { ScrollArea } from '@/design/primitives';

function renderAttachmentPart(msgId: string, part: Extract<ChatPart, { type: 'attachment' }>) {
  const isImage = part.mime.startsWith('image/') && Boolean(part.presignedUrl);
  if (isImage && part.presignedUrl) {
    return (
      <a
        key={`${msgId}-img-${part.blobId}`}
        href={part.presignedUrl}
        target="_blank"
        rel="noreferrer"
        className="block overflow-hidden rounded-md shadow-float transition-opacity hover:opacity-90"
      >
        <img
          src={part.presignedUrl}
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
    return (
      <a
        key={`${msgId}-file-${part.blobId}`}
        href={part.presignedUrl}
        target="_blank"
        rel="noreferrer"
        className="inline-block transition-opacity hover:opacity-80"
      >
        {content}
      </a>
    );
  }

  return <span key={`${msgId}-file-${part.blobId}`}>{content}</span>;
}

function MessageItem({
  message,
  animateEntrance,
}: {
  message: ChatMessage;
  animateEntrance: boolean;
}) {
  const motionInitial = animateEntrance ? 'initial' : false;

  if (message.role === 'user') {
    return (
      <motion.div
        variants={ITEM_VARIANTS}
        initial={motionInitial}
        animate="animate"
        transition={SPRING_FLUID}
        className="flex justify-end"
      >
        <div className="max-w-[80%] space-y-2 rounded-lg rounded-br-sm bg-wash px-4 py-2.5 text-base leading-relaxed text-primary">
          {message.parts.map((part) =>
            part.type === 'text' ? (
              <p
                key={`${message.id}-t-${part.text.length}-${part.text.slice(0, 16)}`}
                className="whitespace-pre-wrap break-words"
              >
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
      className="flex justify-start"
    >
      <div className="homie-prose max-w-[94%] space-y-2 py-0.5 text-base text-primary">
        {message.parts.map((part) =>
          part.type === 'text' ? (
            <Streamdown key={`${message.id}-md-${part.text.length}-${part.text.slice(0, 16)}`}>
              {part.text}
            </Streamdown>
          ) : (
            renderAttachmentPart(message.id, part)
          ),
        )}
        {message.interrupted ? <span className="text-2xs text-muted">已中止</span> : null}
      </div>
    </motion.div>
  );
}

function LiveStreamBlock({ stream }: { stream: StreamPreview }) {
  const [reasoningOpen, setReasoningOpen] = useState(false);

  const cueLabel = stream.activeCapability
    ? stream.activeCapability
    : stream.reasoningText
      ? '思考中'
      : '回应中';

  return (
    <motion.div
      variants={ITEM_VARIANTS}
      initial="initial"
      animate="animate"
      exit="exit"
      transition={SPRING_FLUID}
      className="max-w-[94%] space-y-2 py-0.5"
    >
      <button
        type="button"
        onClick={() => {
          if (stream.reasoningText) setReasoningOpen((v) => !v);
        }}
        className="inline-flex cursor-pointer items-center gap-1.5 text-xs font-medium text-accent outline-none"
      >
        <span className="relative flex h-2 w-2">
          <span className="homie-pulse-ring absolute inline-flex h-full w-full rounded-pill bg-accent" />
          <span className="relative inline-flex h-2 w-2 rounded-pill bg-accent" />
        </span>
        <span className="font-mono">{cueLabel}</span>
        {stream.reasoningText ? (
          reasoningOpen ? (
            <CaretDownIcon className="h-3 w-3 text-muted" />
          ) : (
            <CaretRightIcon className="h-3 w-3 text-muted" />
          )
        ) : null}
      </button>

      <AnimatePresence initial={false}>
        {reasoningOpen && stream.reasoningText ? (
          <motion.div
            initial={{ opacity: 0, height: 0 }}
            animate={{ opacity: 1, height: 'auto' }}
            exit={{ opacity: 0, height: 0 }}
            transition={SPRING_FLUID}
            className="overflow-hidden"
          >
            <p className="rounded-sm bg-wash px-3 py-2 text-xs leading-relaxed whitespace-pre-wrap text-secondary">
              {stream.reasoningText}
            </p>
          </motion.div>
        ) : null}
      </AnimatePresence>

      {stream.textPreview ? (
        <div className="homie-prose text-base text-primary">
          <Streamdown>{stream.textPreview}</Streamdown>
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
  const messages = useHomieStore((s) => s.chat.messages);
  const stream = useHomieStore((s) => s.chat.stream);
  const hasMoreHistory = useHomieStore((s) => s.chat.hasMoreHistory);
  const oldestEventId = useHomieStore((s) => s.chat.oldestEventId);
  const loadHistory = useHomieStore((s) => s.loadHistory);

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const nearBottomRef = useRef(true);
  const loadingOlderRef = useRef(false);
  const settledIdsRef = useRef<Set<string>>(new Set());
  const wasLiveVisibleRef = useRef(false);
  const [showJumpDown, setShowJumpDown] = useState(false);

  // Only animate messages that arrive live while Panel is already hydrated and visible.
  // Messages loaded during hydration or received while Panel was closed settle immediately
  // (opacity: 1, y: 0) so opening Panel never replays a "reloading" cascade.
  const liveVisible = hydrated && panelOpen;
  if (!liveVisible || !wasLiveVisibleRef.current) {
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

  // Pin synchronously to bottom BEFORE paint when Panel opens or new messages/stream deltas arrive.
  const latestMsgId = messages.at(-1)?.id;
  const streamLen = stream.textPreview.length + stream.reasoningText.length;
  // biome-ignore lint/correctness/useExhaustiveDependencies: intentionally trigger pre-paint scroll on panel reveal & growth
  useLayoutEffect(() => {
    if (nearBottomRef.current) {
      scrollToBottom(false);
    }
  }, [latestMsgId, panelOpen, stream.active, streamLen, scrollToBottom]);

  const handleScroll = useCallback(() => {
    const el = viewportRef.current;
    if (!el || !panelOpen) return;
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    const isNear = distFromBottom < 72;
    nearBottomRef.current = isNear;
    setShowJumpDown(!isNear && messages.length > 0);

    // Load older persisted history seamlessly ONLY when the user scrolls near the top of a
    // genuinely scrollable viewport (never on initial empty/hidden layout).
    if (
      el.scrollHeight > el.clientHeight + 24 &&
      el.scrollTop < 28 &&
      hasMoreHistory &&
      !loadingOlderRef.current
    ) {
      loadingOlderRef.current = true;
      const prevHeight = el.scrollHeight;
      void loadHistory({ beforeId: oldestEventId, limit: 50 })
        .then(() => {
          requestAnimationFrame(() => {
            const node = viewportRef.current;
            if (node) {
              node.scrollTop = node.scrollHeight - prevHeight;
            }
          });
        })
        .finally(() => {
          loadingOlderRef.current = false;
        });
    }
  }, [hasMoreHistory, loadHistory, messages.length, oldestEventId, panelOpen]);

  return (
    <div className="relative min-h-0 flex-1">
      <ScrollArea
        feathered
        viewportRef={viewportRef}
        onScroll={handleScroll}
        className="h-full"
        viewportClassName="px-6 pt-4 pb-8 space-y-5"
      >
        {messages.map((msg) => (
          <MessageItem
            key={msg.id}
            message={msg}
            animateEntrance={liveVisible && !settledIdsRef.current.has(msg.id)}
          />
        ))}

        <AnimatePresence>
          {stream.active ? <LiveStreamBlock stream={stream} /> : null}
        </AnimatePresence>
      </ScrollArea>

      <AnimatePresence>
        {showJumpDown ? (
          <motion.button
            type="button"
            initial={{ opacity: 0, y: 8, scale: 0.9 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 8, scale: 0.9 }}
            transition={SPRING_SNAPPY}
            onClick={() => scrollToBottom(true)}
            aria-label="回到底部"
            className="absolute right-6 bottom-3 z-20 flex h-8 w-8 cursor-pointer items-center justify-center rounded-pill bg-floating text-secondary shadow-float transition-colors hover:text-primary"
          >
            <ArrowDownIcon className="h-3.5 w-3.5" />
          </motion.button>
        ) : null}
      </AnimatePresence>
    </div>
  );
}
