import type { HTMLAttributes, ReactNode } from 'react';
import { cn } from '@/design/cn';

export interface SurfaceRowProps extends HTMLAttributes<HTMLDivElement> {
  lifted?: boolean;
}

/** Borderless tonal surface row used consistently across Bots, Extensions, and Settings. */
export function SurfaceRow({ lifted = false, className, ...props }: SurfaceRowProps) {
  return (
    <div
      className={cn(
        'rounded-md px-4 py-3 text-primary transition-colors',
        lifted ? 'homie-tactile' : 'homie-row-luminous',
        className,
      )}
      {...props}
    />
  );
}

export interface EmptyStateProps {
  icon?: ReactNode;
  label: string;
  action?: ReactNode;
  className?: string;
}

/** Minimal zero-border, zero-fluff empty state. */
export function EmptyState({ icon, label, action, className }: EmptyStateProps) {
  return (
    <div
      className={cn(
        'flex flex-col items-center justify-center gap-2.5 py-12 text-center select-none',
        className,
      )}
    >
      {icon ? <div className="text-muted opacity-55">{icon}</div> : null}
      <p className="text-sm text-muted">{label}</p>
      {action ? <div className="pt-1">{action}</div> : null}
    </div>
  );
}
