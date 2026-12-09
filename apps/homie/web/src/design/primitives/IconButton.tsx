import { Tooltip } from '@base-ui/react/tooltip';
import { motion } from 'motion/react';
import type { ReactNode } from 'react';
import { cn } from '@/design/cn';

export interface IconButtonProps {
  label: string;
  active?: boolean;
  onClick?: () => void;
  className?: string;
  children: ReactNode;
}

export function IconButton({
  label,
  active = false,
  onClick,
  className,
  children,
}: IconButtonProps) {
  return (
    <Tooltip.Root>
      <Tooltip.Trigger
        render={
          <motion.button
            type="button"
            aria-label={label}
            onClick={onClick}
            whileTap={{ scale: 0.93 }}
            transition={{ type: 'spring', stiffness: 520, damping: 30 }}
            className={cn(
              'relative flex h-9 w-9 cursor-pointer items-center justify-center rounded-md transition-colors outline-none focus-visible:ring-2 focus-visible:ring-accent',
              active ? 'text-primary' : 'text-muted hover:bg-hover hover:text-primary',
              className,
            )}
          >
            {children}
          </motion.button>
        }
      />
      <Tooltip.Portal>
        <Tooltip.Positioner side="right" sideOffset={8}>
          <Tooltip.Popup className="z-50 rounded-sm border border-border-subtle bg-elevated px-2 py-1 text-xs font-medium text-primary shadow-panel">
            {label}
          </Tooltip.Popup>
        </Tooltip.Positioner>
      </Tooltip.Portal>
    </Tooltip.Root>
  );
}
