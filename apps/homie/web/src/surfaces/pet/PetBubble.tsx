import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useRef, useState } from 'react';
import type { PetBubble as PetBubbleData } from '@/bridge/generated';
import { CloseIcon } from '@/design/icons';
import { SPRING_FLUID } from '@/design/motion';

export interface PetBubbleProps {
  bubble: PetBubbleData | null;
  onOpen: () => void;
  onDismiss: () => void;
}

const AUTO_DISMISS_MS = 8_000;

/**
 * Non-activating frosted speech/thought bubble floating gently above Homie.
 * Hover pauses auto-dismiss; clicking opens Panel on the Chat tab and clears the bubble.
 */
export function PetBubble({ bubble, onOpen, onDismiss }: PetBubbleProps) {
  const [hovered, setHovered] = useState(false);
  const onDismissRef = useRef(onDismiss);
  onDismissRef.current = onDismiss;
  const bubbleId = bubble?.id ?? null;

  useEffect(() => {
    if (!bubbleId || hovered) return;
    const timer = window.setTimeout(() => {
      onDismissRef.current();
    }, AUTO_DISMISS_MS);
    return () => window.clearTimeout(timer);
  }, [bubbleId, hovered]);

  return (
    <div className="flex h-[62px] w-full items-end justify-center px-3 pb-1">
      <AnimatePresence mode="wait">
        {bubble ? (
          <motion.div
            key={bubble.id}
            data-no-drag="true"
            initial={{ opacity: 0, y: 8, scale: 0.92 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 5, scale: 0.94 }}
            transition={SPRING_FLUID}
            onMouseEnter={() => setHovered(true)}
            onMouseLeave={() => setHovered(false)}
            className="group relative max-w-[214px]"
          >
            <button
              type="button"
              onClick={onOpen}
              className="block max-w-full cursor-pointer rounded-md bg-floating px-3 py-1.5 text-left text-xs leading-snug text-primary shadow-float backdrop-blur-xl transition-transform outline-none active:scale-[0.97]"
            >
              <span className="line-clamp-2 break-words">{bubble.text}</span>
            </button>

            <button
              type="button"
              aria-label="关闭气泡"
              onClick={(ev) => {
                ev.stopPropagation();
                onDismiss();
              }}
              className="absolute -top-1.5 -right-1.5 flex h-4.5 w-4.5 cursor-pointer items-center justify-center rounded-pill bg-floating text-muted opacity-0 shadow-float transition-opacity group-hover:opacity-100 hover:text-primary"
            >
              <CloseIcon className="h-2.5 w-2.5" />
            </button>
          </motion.div>
        ) : null}
      </AnimatePresence>
    </div>
  );
}
