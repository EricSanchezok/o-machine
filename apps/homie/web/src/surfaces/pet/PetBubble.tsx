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
  onExitComplete?: () => void;
}

const SHORT_REPLY_MAX_CHARS = 90;
const SHORT_AUTO_DISMISS_MS = 12_000;

/**
 * Full-lifecycle sculpted speech bubble floating organically above Homie.
 *
 * - Unified single `<motion.div key="pet-bubble">` across thinking/tool capsule -> committed
 *   scrollable reply (never leaks private Foreground monologue, zero unmount flicker).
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
  onExitComplete,
}: PetBubbleProps) {
  const streaming = useHomieStore((s) => s.chat.stream.active && !s.chat.stream.silent);
  const activeCapability = useHomieStore((s) => s.chat.stream.activeCapability);

  const [hovered, setHovered] = useState(false);
  const [userScrolled, setUserScrolled] = useState(false);
  const [isOverflowing, setIsOverflowing] = useState(false);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const onDismissRef = useRef(onDismiss);
  onDismissRef.current = onDismiss;

  const hasCommittedBubble = !dnd && bubble !== null;
  const isThinkingPill = !dnd && !hasCommittedBubble && streaming;
  const displayText = hasCommittedBubble ? bubble.text : null;
  const committedId = hasCommittedBubble ? bubble.id : null;
  const truncated = hasCommittedBubble && bubble.truncated;
  const visible = isThinkingPill || displayText !== null;

  useEffect(() => {
    setUserScrolled(false);
    const box = scrollRef.current;
    if (box && committedId) {
      box.scrollTop = 0;
    }
  }, [committedId]);

  const displayLen = displayText?.length ?? 0;
  useEffect(() => {
    const box = scrollRef.current;
    if (!box || displayLen === 0) {
      setIsOverflowing(false);
      return;
    }
    setIsOverflowing(box.scrollHeight > box.clientHeight + 3);
  }, [displayLen]);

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
    if (box.scrollTop > 4) {
      setUserScrolled(true);
    }
  }

  const showFooter = hasCommittedBubble && (hovered || truncated);

  return (
    <div className="flex h-full w-full flex-col items-center justify-end px-3 pt-2 pb-1.5">
      <AnimatePresence onExitComplete={onExitComplete}>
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
                  <PetMarkdown text={displayText} streaming={false} />
                </div>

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
