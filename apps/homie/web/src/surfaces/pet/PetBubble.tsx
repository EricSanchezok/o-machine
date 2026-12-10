import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useRef, useState } from 'react';
import type { PetBubble as PetBubbleData } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { CloseIcon, ExpandDetailIcon, ReplyIcon, StopIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { PetMarkdown } from '@/surfaces/pet/petMarkdown';

export interface PetBubbleProps {
  bubble: PetBubbleData | null;
  dnd: boolean;
  composerOpen: boolean;
  onReply: () => void;
  onOpenPanel: () => void;
  onCancelTurn: () => void;
  onDismiss: () => void;
}

const SHORT_REPLY_MAX_CHARS = 90;
const SHORT_AUTO_DISMISS_MS = 12_000;

/**
 * Full-lifecycle sculpted speech bubble floating organically above Homie.
 *
 * - Unified single `<motion.div key="pet-bubble">` across thinking/tool capsule -> live streaming
 *   Markdown -> committed scrollable reply (zero unmount flicker, zero WebKit backdrop-blur tear).
 * - Renders inline Markdown cleanly (`PetMarkdown`), grows elastically up to ~6 lines with smooth
 *   mouse-wheel scrolling, and pairs two tiny porcelain/glass pointer beads toward Homie's antenna.
 * - Smart retention: short replies (`<= 90` chars) fade cleanly after 12s; medium/long or scrolled
 *   replies stay patiently until dismissed, followed up, or superseded by a new turn.
 */
export function PetBubble({
  bubble,
  dnd,
  composerOpen,
  onReply,
  onOpenPanel,
  onCancelTurn,
  onDismiss,
}: PetBubbleProps) {
  const streaming = useHomieStore((s) => s.chat.stream.active);
  const streamText = useHomieStore((s) => s.chat.stream.textPreview);
  const activeCapability = useHomieStore((s) => s.chat.stream.activeCapability);

  const [hovered, setHovered] = useState(false);
  const [userScrolled, setUserScrolled] = useState(false);
  const [isOverflowing, setIsOverflowing] = useState(false);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const onDismissRef = useRef(onDismiss);
  onDismissRef.current = onDismiss;

  const trimmedStream = streamText.trim();
  const hasCommittedBubble = !dnd && bubble !== null;
  const isLiveStream = !dnd && !hasCommittedBubble && streaming && trimmedStream.length > 0;
  const isThinkingPill = !dnd && !hasCommittedBubble && streaming && trimmedStream.length === 0;
  const displayText = hasCommittedBubble ? bubble.text : isLiveStream ? trimmedStream : null;
  const committedId = hasCommittedBubble ? bubble.id : null;
  const truncated = hasCommittedBubble && bubble.truncated;
  const visible = isThinkingPill || displayText !== null;

  // Reset user scroll tracking when a fresh committed bubble arrives or bubble hides.
  useEffect(() => {
    setUserScrolled(false);
    const box = scrollRef.current;
    if (box && committedId) {
      box.scrollTop = 0;
    }
  }, [committedId]);

  // Measure overflow for feathering and auto-follow live streaming tail unless user scrolled up.
  const displayLen = displayText?.length ?? 0;
  useEffect(() => {
    const box = scrollRef.current;
    if (!box || displayLen === 0) {
      setIsOverflowing(false);
      return;
    }
    setIsOverflowing(box.scrollHeight > box.clientHeight + 3);
    if (isLiveStream && !userScrolled) {
      box.scrollTop = box.scrollHeight;
    }
  }, [displayLen, isLiveStream, userScrolled]);

  // Smart retention: only gently auto-dismiss brief single-thought replies; never yank away long
  // or scrolled replies mid-read, and always pause while hovered or while typing a follow-up.
  const isShortReply =
    hasCommittedBubble && !truncated && !userScrolled && displayLen <= SHORT_REPLY_MAX_CHARS;
  useEffect(() => {
    if (!committedId || !isShortReply || streaming || hovered || composerOpen) return;
    const timer = window.setTimeout(() => {
      onDismissRef.current();
    }, SHORT_AUTO_DISMISS_MS);
    return () => window.clearTimeout(timer);
  }, [committedId, composerOpen, hovered, isShortReply, streaming]);

  function handleContentScroll() {
    const box = scrollRef.current;
    if (!box) return;
    const nearBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 10;
    if (isLiveStream) {
      setUserScrolled(!nearBottom);
    } else if (box.scrollTop > 4) {
      setUserScrolled(true);
    }
  }

  const showFooter = hasCommittedBubble && (hovered || truncated);

  return (
    <div className="flex min-h-[160px] w-full flex-1 flex-col items-center justify-end px-3 pt-2 pb-1.5">
      <AnimatePresence>
        {visible ? (
          <motion.div
            key="pet-bubble"
            data-no-drag="true"
            initial={{ opacity: 0, y: 10, scale: 0.92 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 6, scale: 0.94 }}
            transition={SPRING_FLUID}
            onMouseEnter={() => setHovered(true)}
            onMouseLeave={() => setHovered(false)}
            className="flex max-w-full flex-col items-center"
          >
            {isThinkingPill ? (
              <div className="homie-tactile inline-flex items-center gap-2 rounded-pill py-1.5 pr-2 pl-3 text-xs text-secondary">
                <span aria-hidden="true" className="inline-flex items-center gap-1">
                  <span
                    className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-accent"
                    style={{ animationDelay: '0ms' }}
                  />
                  <span
                    className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-accent"
                    style={{ animationDelay: '160ms' }}
                  />
                  <span
                    className="homie-think-dot h-1.5 w-1.5 rounded-pill bg-accent"
                    style={{ animationDelay: '320ms' }}
                  />
                </span>
                <span className="max-w-[168px] truncate font-medium">
                  {activeCapability === 'send'
                    ? '回复中'
                    : activeCapability
                      ? activeCapability
                      : '思考中'}
                </span>
                <motion.button
                  type="button"
                  title="停止"
                  aria-label="停止"
                  whileTap={{ scale: 0.88 }}
                  transition={SPRING_SNAPPY}
                  onClick={onCancelTurn}
                  className="flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-pill bg-wash text-muted transition-colors outline-none hover:bg-err-wash hover:text-err"
                >
                  <StopIcon className="h-2.5 w-2.5" />
                </motion.button>
              </div>
            ) : displayText ? (
              <div className="homie-tactile w-fit max-w-[288px] overflow-hidden rounded-lg text-left text-xs leading-relaxed text-primary">
                <div
                  ref={scrollRef}
                  onScroll={handleContentScroll}
                  className={cn(
                    'homie-scroll max-h-[108px] overflow-y-auto px-3.5 py-2.5 select-text',
                    isOverflowing && 'pet-bubble-scroll',
                  )}
                >
                  <PetMarkdown text={displayText} streaming={isLiveStream} />
                </div>

                {/* Live stream subtle stop action on hover */}
                {isLiveStream && hovered ? (
                  <div className="flex items-center justify-end px-2.5 pt-0.5 pb-2">
                    <motion.button
                      type="button"
                      whileTap={{ scale: 0.92 }}
                      transition={SPRING_SNAPPY}
                      onClick={onCancelTurn}
                      className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-pill bg-err-wash px-2.5 text-2xs font-medium text-err transition-colors outline-none hover:bg-wash-hover"
                    >
                      <StopIcon className="h-2.5 w-2.5" />
                      <span>停止</span>
                    </motion.button>
                  </div>
                ) : null}

                {/* Committed reply integrated action bar (comfortable hit targets, zero micro-corner buttons) */}
                {showFooter ? (
                  <div className="flex items-center justify-between gap-2 px-2.5 pt-0.5 pb-2">
                    <motion.button
                      type="button"
                      whileTap={{ scale: 0.92 }}
                      transition={SPRING_SNAPPY}
                      onClick={onReply}
                      className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-pill bg-wash px-2.5 text-2xs font-medium text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                    >
                      <ReplyIcon className="h-3 w-3" />
                      <span>追问</span>
                    </motion.button>

                    <div className="flex items-center gap-1">
                      <motion.button
                        type="button"
                        whileTap={{ scale: 0.92 }}
                        transition={SPRING_SNAPPY}
                        onClick={onOpenPanel}
                        className={cn(
                          'inline-flex h-6 cursor-pointer items-center gap-1 rounded-pill px-2.5 text-2xs font-medium transition-colors outline-none',
                          truncated
                            ? 'bg-accent-wash text-accent hover:bg-wash-hover'
                            : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                        )}
                      >
                        <ExpandDetailIcon className="h-3 w-3" />
                        <span>{truncated ? '看全文' : '主面板'}</span>
                      </motion.button>

                      <motion.button
                        type="button"
                        title="收起气泡"
                        aria-label="收起气泡"
                        whileTap={{ scale: 0.9 }}
                        transition={SPRING_SNAPPY}
                        onClick={onDismiss}
                        className="flex h-6 w-6 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash hover:text-primary"
                      >
                        <CloseIcon className="h-3 w-3" />
                      </motion.button>
                    </div>
                  </div>
                ) : null}
              </div>
            ) : null}

            {/* Organic sculpted porcelain/glass speech beads connecting down toward Homie's antenna */}
            <div aria-hidden="true" className="mt-1 flex flex-col items-center gap-0.5">
              <span className="homie-tactile h-2 w-2 rounded-pill" />
              <span className="homie-tactile h-1 w-1 rounded-pill opacity-85" />
            </div>
          </motion.div>
        ) : null}
      </AnimatePresence>
    </div>
  );
}
