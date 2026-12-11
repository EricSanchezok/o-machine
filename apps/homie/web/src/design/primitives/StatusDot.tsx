import { Tooltip } from '@base-ui/react/tooltip';
import { cn } from '@/design/cn';

export type StatusDotTone = 'ok' | 'idle' | 'warn' | 'err';

export interface StatusDotProps {
  tone: StatusDotTone;
  tooltip: string;
  className?: string;
}

const TONE_CLASS: Record<StatusDotTone, string> = {
  ok: 'bg-ok',
  idle: 'border border-muted/60 bg-transparent',
  warn: 'bg-warn',
  err: 'bg-err',
};

/**
 * Minimal 6px semantic status indicator dot with a hover tooltip (zero inline text clutter).
 */
export function StatusDot({ tone, tooltip, className }: StatusDotProps) {
  return (
    <Tooltip.Root>
      <Tooltip.Trigger
        render={
          <span
            role="img"
            aria-label={tooltip}
            className={cn(
              'inline-block h-1.5 w-1.5 shrink-0 rounded-pill',
              TONE_CLASS[tone],
              className,
            )}
          />
        }
      />
      <Tooltip.Portal>
        <Tooltip.Positioner side="top" sideOffset={6}>
          <Tooltip.Popup className="z-50 rounded-pill bg-floating px-2.5 py-1 text-2xs font-medium text-primary shadow-float select-none">
            {tooltip}
          </Tooltip.Popup>
        </Tooltip.Positioner>
      </Tooltip.Portal>
    </Tooltip.Root>
  );
}
