import { Tooltip } from '@base-ui/react/tooltip';
import { cn } from '@/design/cn';

export type StatusDotTone = 'ok' | 'idle' | 'warn' | 'err';

export interface StatusDotProps {
  tone: StatusDotTone;
  tooltip?: string;
  pulse?: boolean;
  className?: string;
}

const TONE_CLASS: Record<StatusDotTone, string> = {
  ok: 'bg-ok',
  idle: 'border border-muted/60 bg-transparent',
  warn: 'bg-warn',
  err: 'bg-err',
};

/**
 * Minimal 6px semantic status indicator dot with optional pulse ring and hover tooltip
 * (renders above all Dialogs/Sheets/Popovers via `z-70` on `Tooltip.Positioner`).
 */
export function StatusDot({ tone, tooltip, pulse = false, className }: StatusDotProps) {
  const pulseRing =
    pulse && tone !== 'idle' ? (
      <span
        aria-hidden="true"
        className={cn(
          'homie-pulse-ring pointer-events-none absolute inset-0 rounded-pill opacity-60',
          TONE_CLASS[tone],
        )}
      />
    ) : null;

  const baseClass = cn(
    'relative inline-block h-1.5 w-1.5 shrink-0 rounded-pill',
    TONE_CLASS[tone],
    className,
  );

  if (!tooltip) {
    return (
      <span aria-hidden="true" className={baseClass}>
        {pulseRing}
      </span>
    );
  }

  return (
    <Tooltip.Root>
      <Tooltip.Trigger
        render={
          <span role="img" aria-label={tooltip} className={baseClass}>
            {pulseRing}
          </span>
        }
      />
      <Tooltip.Portal>
        <Tooltip.Positioner side="top" sideOffset={6} className="z-70">
          <Tooltip.Popup className="rounded-pill bg-floating px-2.5 py-1 text-2xs font-medium text-primary shadow-float transition-[transform,opacity] duration-150 ease-out select-none data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
            {tooltip}
          </Tooltip.Popup>
        </Tooltip.Positioner>
      </Tooltip.Portal>
    </Tooltip.Root>
  );
}
