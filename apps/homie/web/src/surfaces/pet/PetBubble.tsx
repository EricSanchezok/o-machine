import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useRef, useState } from 'react';
import type { PetBubble as PetBubbleData } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { CloseIcon, ExpandDetailIcon, ReplyIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';

export interface PetBubbleProps {
  bubble: PetBubbleData | null;
  dnd: boolean;
  onReply: () => void;
  onOpenPanel: () => void;
  onDismiss: () => void;
}

const SHORT_AUTO_DISMISS_MS = 9_000;
const LONG_AUTO_DISMISS_MS = 14_000;
const LONG_TEXT_THRESHOLD_CHARS = 60;

/**
 * Non-activating speech bubble floating gently above Homie.
 *
 * - Subscribes directly to `chat.stream` so streaming deltas never re-render `PetSurface` or
 *   `BoopFaceAvatar`.
 * - Keeps ONE persistent `<motion.div key="pet-bubble">` across live streaming -> committed reply
 *   handoff (zero unmount/remount flash) and avoids `backdrop-blur` over transparent `WKWebView`
 *   alpha (which triggers CoreAnimation `CABackdropLayer` tearing when text resizes).
 * - Auto-scrolls long live streams smoothly inside a 3-line viewport (`50px`) so the bubble stays
 *   comfortably inside the `76px` header slot with clearance for hover micro-actions.
 */
export function PetBubble({ bubble, dnd, onReply, onOpenPanel, onDismiss }: PetBubbleProps) {
  const streaming = useHomieStore((s) => s.chat.stream.active);
  const streamText = useHomieStore((s) => s.chat.stream.textPreview);

  const [hovered, setHovered] = useState(false);
  const textBoxRef = useRef<HTMLDivElement | null>(null);
  const onDismissRef = useRef(onDismiss);
  onDismissRef.current = onDismiss;

  const trimmedStream = streamText.trim();
  const hasCommittedBubble = !dnd && bubble !== null;
  const isLiveStream = !dnd && !hasCommittedBubble && streaming && trimmedStream.length > 0;
  const displayText = hasCommittedBubble ? bubble.text : isLiveStream ? trimmedStream : null;
  const committedId = hasCommittedBubble ? bubble.id : null;
  const truncated = hasCommittedBubble && bubble.truncated;
  const dismissDelayMs =
    (displayText?.length ?? 0) > LONG_TEXT_THRESHOLD_CHARS
      ? LONG_AUTO_DISMISS_MS
      : SHORT_AUTO_DISMISS_MS;

  // Follow the live tail while streaming; reset to top once committed so replies read cleanly.
  const displayLen = displayText?.length ?? 0;
  useEffect(() => {
    const box = textBoxRef.current;
    if (!box || displayLen === 0) return;
    box.scrollTop = isLiveStream ? box.scrollHeight : 0;
  }, [displayLen, isLiveStream]);

  // Auto-dismiss committed bubbles only after streaming finishes and when not hovered.
  useEffect(() => {
    if (!committedId || streaming || hovered) return;
    const timer = window.setTimeout(() => {
      onDismissRef.current();
    }, dismissDelayMs);
    return () => window.clearTimeout(timer);
  }, [committedId, dismissDelayMs, hovered, streaming]);

  return (
    <div className="flex h-[76px] w-full shrink-0 items-end justify-center px-3 pt-2.5 pb-1">
      <AnimatePresence>
        {displayText ? (
          <motion.div
            key="pet-bubble"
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
              className="block max-w-full cursor-pointer rounded-md bg-floating px-3 py-1.5 text-left text-xs leading-snug text-primary shadow-float transition-transform outline-none active:scale-[0.98]"
            >
              <div
                ref={textBoxRef}
                className={cn(
                  'max-h-[50px] overflow-hidden break-words whitespace-pre-wrap',
                  !isLiveStream && 'line-clamp-3',
                )}
              >
                {displayText}
                {isLiveStream ? (
                  <span
                    aria-hidden="true"
                    className="ml-1 inline-block h-1.5 w-1.5 rounded-pill bg-accent align-middle opacity-80"
                  />
                ) : null}
              </div>
            </button>

            {/* Discreet hover micro-action pill: Reply inline | Expand detail in Panel | Dismiss */}
            {!isLiveStream ? (
              <div className="absolute -top-2.5 -right-1.5 flex scale-90 items-center gap-0.5 rounded-pill bg-floating p-0.5 opacity-0 shadow-popover transition-all duration-150 group-hover:scale-100 group-hover:opacity-100">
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
