import { Tooltip } from '@base-ui/react/tooltip';
import { motion } from 'motion/react';
import type { ReactNode } from 'react';
import { cn } from '@/design/cn';
import { SPRING_SNAPPY } from '@/design/motion';

export interface IconButtonProps {
  label: string;
  active?: boolean;
  disabled?: boolean;
  dotTone?: 'ok' | 'accent' | 'warn' | 'err';
  tooltipSide?: 'top' | 'bottom' | 'left' | 'right';
  onClick?: () => void;
  className?: string;
  children: ReactNode;
}

const DOT_CLASS: Record<NonNullable<IconButtonProps['dotTone']>, string> = {
  ok: 'bg-ok',
  accent: 'bg-accent',
  warn: 'bg-warn',
  err: 'bg-err',
};

export function IconButton({
  label,
  active = false,
  disabled = false,
  dotTone,
  tooltipSide = 'bottom',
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
            disabled={disabled}
            onClick={onClick}
            whileTap={{ scale: 0.91 }}
            transition={SPRING_SNAPPY}
            className={cn(
              'group relative flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-pill transition-colors outline-none select-none disabled:pointer-events-none disabled:opacity-40',
              active ? 'text-primary' : 'text-muted hover:bg-wash hover:text-primary',
              className,
            )}
          >
            {children}
            {dotTone ? (
              <span
                className={cn(
                  'pointer-events-none absolute top-1.5 right-1.5 h-1.5 w-1.5 rounded-pill',
                  DOT_CLASS[dotTone],
                )}
              />
            ) : null}
          </motion.button>
        }
      />
      <Tooltip.Portal>
        <Tooltip.Positioner side={tooltipSide} sideOffset={6} className="z-70">
          <Tooltip.Popup className="rounded-pill bg-floating px-2.5 py-1 text-2xs font-medium text-primary shadow-float transition-[transform,opacity] duration-150 ease-out select-none data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
            {label}
          </Tooltip.Popup>
        </Tooltip.Positioner>
      </Tooltip.Portal>
    </Tooltip.Root>
  );
}
