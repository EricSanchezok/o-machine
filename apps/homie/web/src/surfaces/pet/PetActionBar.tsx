import { motion } from 'motion/react';
import { cn } from '@/design/cn';
import { ChatIcon, DndIcon, DockEdgeIcon, PanelExpandIcon } from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';

export interface PetActionBarProps {
  dnd: boolean;
  docked: boolean;
  onOpenComposer: () => void;
  onToggleDnd: () => void;
  onToggleDock: () => void;
  onOpenPanel: () => void;
  onPointerActivity: () => void;
}

/**
 * Compact, borderless 4-icon floating pill beneath Homie (`PetActionBar`).
 *
 * Strictly tokenized against `tokens.css` (Warm Ivory & Clear Glass, Light & Dark) with zero
 * heavy UI dependencies so `PetSurface` stays cleanly isolated from `PanelSurface`.
 */
export function PetActionBar({
  dnd,
  docked,
  onOpenComposer,
  onToggleDnd,
  onToggleDock,
  onOpenPanel,
  onPointerActivity,
}: PetActionBarProps) {
  return (
    <motion.div
      data-no-drag="true"
      initial={{ opacity: 0, y: -8, scale: 0.9 }}
      animate={{ opacity: 1, y: 0, scale: 1 }}
      exit={{ opacity: 0, y: -6, scale: 0.92 }}
      transition={SPRING_FLUID}
      onPointerEnter={onPointerActivity}
      onPointerMove={onPointerActivity}
      role="toolbar"
      aria-label="Homie 快捷动作"
      className="inline-flex items-center gap-1 rounded-pill bg-floating p-1 shadow-popover backdrop-blur-2xl"
    >
      <motion.button
        type="button"
        title="聊一句"
        aria-label="聊一句"
        whileTap={{ scale: 0.9 }}
        transition={SPRING_SNAPPY}
        onClick={onOpenComposer}
        className="flex h-8 w-8 cursor-pointer items-center justify-center rounded-pill bg-accent text-accent-fg shadow-xs transition-colors outline-none hover:bg-accent-hover focus:outline-none"
      >
        <ChatIcon className="h-4 w-4" />
      </motion.button>

      <motion.button
        type="button"
        title={dnd ? '关闭勿扰' : '勿扰休眠'}
        aria-label={dnd ? '关闭勿扰' : '勿扰休眠'}
        aria-pressed={dnd}
        whileTap={{ scale: 0.9 }}
        transition={SPRING_SNAPPY}
        onClick={onToggleDnd}
        className={cn(
          'flex h-8 w-8 cursor-pointer items-center justify-center rounded-pill transition-colors outline-none focus:outline-none',
          dnd ? 'bg-accent-wash text-accent' : 'text-secondary hover:bg-wash hover:text-primary',
        )}
      >
        <DndIcon className="h-4 w-4" />
      </motion.button>

      <motion.button
        type="button"
        title={docked ? '取消贴边躲藏' : '贴边半探头躲藏'}
        aria-label={docked ? '取消贴边躲藏' : '贴边半探头躲藏'}
        aria-pressed={docked}
        whileTap={{ scale: 0.9 }}
        transition={SPRING_SNAPPY}
        onClick={onToggleDock}
        className={cn(
          'flex h-8 w-8 cursor-pointer items-center justify-center rounded-pill transition-colors outline-none focus:outline-none',
          docked ? 'bg-accent-wash text-accent' : 'text-secondary hover:bg-wash hover:text-primary',
        )}
      >
        <DockEdgeIcon className="h-4 w-4" />
      </motion.button>

      <motion.button
        type="button"
        title="打开主面板"
        aria-label="打开主面板"
        whileTap={{ scale: 0.9 }}
        transition={SPRING_SNAPPY}
        onClick={onOpenPanel}
        className="flex h-8 w-8 cursor-pointer items-center justify-center rounded-pill text-secondary transition-colors outline-none hover:bg-wash hover:text-primary focus:outline-none"
      >
        <PanelExpandIcon className="h-4 w-4" />
      </motion.button>
    </motion.div>
  );
}
