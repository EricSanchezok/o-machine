import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useRef, useState } from 'react';
import type { PetBubble as PetBubbleData } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { CloseIcon, ExpandDetailIcon, ReplyIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';

export interface PetBubbleProps {
  bubble: PetBubbleData | null;
  streamText: string;
  streaming: boolean;
  dnd: boolean;
  onReply: () => void;
  onOpenPanel: () => void;
  onDismiss: () => void;
}

const SHORT_AUTO_DISMISS_MS = 9_000;
const LONG_AUTO_DISMISS_MS = 14_000;
const LONG_TEXT_THRESHOLD_CHARS = 60;

/**
 * Non-activating frosted speech/thought bubble floating gently above Homie.
 *
 * - Streams live assistant replies in real time right on the Pet stage without forcing Panel open.
 * - Pauses auto-dismiss while streaming or hovered; adapts reading duration (`9s` / `14s`) cleanly.
 * - Reveals discreet hover micro-actions: Reply inline (`PetMiniComposer`), Expand in Panel, Dismiss.
 */
export function PetBubble({
  bubble,
  streamText,
  streaming,
  dnd,
  onReply,
  onOpenPanel,
  onDismiss,
}: PetBubbleProps) {
  const [hovered, setHovered] = useState(false);
  const onDismissRef = useRef(onDismiss);
  onDismissRef.current = onDismiss;

  const trimmedStream = streamText.trim();
  const isLiveStream = !dnd && streaming && trimmedStream.length > 0;
  const displayText = isLiveStream ? trimmedStream : !dnd ? (bubble?.text ?? null) : null;
  const bubbleKey = isLiveStream ? 'live-stream' : (bubble?.id ?? null);
  const truncated = !isLiveStream && Boolean(bubble?.truncated);
  const dismissDelayMs =
    (displayText?.length ?? 0) > LONG_TEXT_THRESHOLD_CHARS
      ? LONG_AUTO_DISMISS_MS
      : SHORT_AUTO_DISMISS_MS;

  useEffect(() => {
    if (!bubbleKey || isLiveStream || hovered) return;
    const timer = window.setTimeout(() => {
      onDismissRef.current();
    }, dismissDelayMs);
    return () => window.clearTimeout(timer);
  }, [bubbleKey, dismissDelayMs, hovered, isLiveStream]);

  return (
    <div className="flex h-[76px] w-full shrink-0 items-end justify-center px-3 pb-1">
      <AnimatePresence mode="wait">
        {displayText && bubbleKey ? (
          <motion.div
            key={bubbleKey}
            data-no-drag="true"
            initial={{ opacity: 0, y: 8, scale: 0.92 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 5, scale: 0.94 }}
            transition={SPRING_FLUID}
            onMouseEnter={() => setHovered(true)}
            onMouseLeave={() => setHovered(false)}
            className="group relative max-w-[236px]"
          >
            <button
              type="button"
              onClick={truncated ? onOpenPanel : onReply}
              className="block max-w-full cursor-pointer rounded-md bg-floating px-3 py-1.5 text-left text-xs leading-snug text-primary shadow-float backdrop-blur-xl transition-transform outline-none active:scale-[0.98]"
            >
              <span className="line-clamp-4 break-words whitespace-pre-wrap">{displayText}</span>
              {isLiveStream ? (
                <span
                  aria-hidden="true"
                  className="ml-1.5 inline-block h-1.5 w-1.5 animate-pulse rounded-pill bg-accent align-middle"
                />
              ) : null}
            </button>

            {/* Discreet hover micro-action pill: Reply inline | Expand detail in Panel | Dismiss */}
            {!isLiveStream ? (
              <div className="absolute -top-2.5 -right-1.5 flex scale-90 items-center gap-0.5 rounded-pill bg-floating p-0.5 opacity-0 shadow-popover backdrop-blur-xl transition-all duration-150 group-hover:scale-100 group-hover:opacity-100">
                <motion.button
                  type="button"
                  title="回一句"
                  aria-label="回一句"
                  whileTap={{ scale: 0.88 }}
                  transition={SPRING_SNAPPY}
                  onClick={(ev) => {
                    ev.stopPropagation();
                    onReply();
                  }}
                  className="flex h-5 w-5 cursor-pointer items-center justify-center rounded-pill text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
                >
                  <ReplyIcon className="h-2.5 w-2.5" />
                </motion.button>

                <motion.button
                  type="button"
                  title="在主面板展开"
                  aria-label="在主面板展开"
                  whileTap={{ scale: 0.88 }}
                  transition={SPRING_SNAPPY}
                  onClick={(ev) => {
                    ev.stopPropagation();
                    onOpenPanel();
                  }}
                  className={cn(
                    'flex h-5 w-5 cursor-pointer items-center justify-center rounded-pill transition-colors outline-none hover:bg-wash',
                    truncated ? 'text-accent' : 'text-secondary hover:text-primary',
                  )}
                >
                  <ExpandDetailIcon className="h-2.5 w-2.5" />
                </motion.button>

                <motion.button
                  type="button"
                  title="关闭气泡"
                  aria-label="关闭气泡"
                  whileTap={{ scale: 0.88 }}
                  transition={SPRING_SNAPPY}
                  onClick={(ev) => {
                    ev.stopPropagation();
                    onDismiss();
                  }}
                  className="flex h-5 w-5 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash hover:text-primary"
                >
                  <CloseIcon className="h-2.5 w-2.5" />
                </motion.button>
              </div>
            ) : null}
          </motion.div>
        ) : null}
      </AnimatePresence>
    </div>
  );
}
