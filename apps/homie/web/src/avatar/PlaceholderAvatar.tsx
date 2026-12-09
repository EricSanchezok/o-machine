import { motion } from 'motion/react';
import type { AvatarViewProps } from '@/avatar/types';

/**
 * Isolated Phase 0 placeholder avatar.
 *
 * Replace this component freely to iterate on Homie's character art direction
 * without touching core networking, windowing, or panel UI.
 */
export function PlaceholderAvatar({ intent, onInteract }: AvatarViewProps) {
  const isSleepy = intent.phase === 'sleepy' || intent.dnd;

  return (
    <motion.button
      type="button"
      aria-label="Homie Companion"
      onClick={() => onInteract({ kind: 'click' })}
      onDoubleClick={() => onInteract({ kind: 'poke' })}
      whileHover={{ scale: 1.05 }}
      whileTap={{ scale: 0.94 }}
      animate={{
        y: isSleepy ? [0, 3, 0] : [0, -5, 0],
      }}
      transition={{
        y: { duration: isSleepy ? 3.8 : 2.6, repeat: Number.POSITIVE_INFINITY, ease: 'easeInOut' },
        scale: { type: 'spring', stiffness: 420, damping: 24 },
      }}
      className="relative flex h-28 w-28 cursor-pointer items-center justify-center rounded-full border-2 border-indigo-400/50 bg-gradient-to-br from-white via-indigo-50 to-indigo-100 shadow-lg outline-none select-none dark:from-indigo-950 dark:via-slate-900 dark:to-indigo-900"
    >
      <span className="flex flex-col items-center gap-1">
        <span className="flex items-center gap-3">
          <span className="h-2.5 w-2 rounded-full bg-indigo-950 dark:bg-indigo-100" />
          <span className="h-2.5 w-2 rounded-full bg-indigo-950 dark:bg-indigo-100" />
        </span>
        <span className="font-mono text-[10px] tracking-wide text-indigo-700/80 dark:text-indigo-200/80">
          {intent.phase}
        </span>
      </span>
    </motion.button>
  );
}
