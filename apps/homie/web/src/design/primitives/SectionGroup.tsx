import type { ReactNode } from 'react';
import { cn } from '@/design/cn';

export interface SectionGroupProps {
  title?: string;
  description?: string;
  action?: ReactNode;
  children: ReactNode;
  className?: string;
}

/**
 * macOS / coss-style grouped inset panel for Settings, Models, and Extensions.
 * Uses subtle hairline dividers and luminous chamfered framing instead of disconnected bars.
 */
export function SectionGroup({
  title,
  description,
  action,
  children,
  className,
}: SectionGroupProps) {
  return (
    <section className={cn('space-y-2', className)}>
      {title || action ? (
        <div className="flex items-end justify-between gap-3 px-1">
          <div className="min-w-0">
            {title ? (
              <h2 className="text-xs font-semibold tracking-wide text-secondary">{title}</h2>
            ) : null}
            {description ? <p className="mt-0.5 text-2xs text-muted">{description}</p> : null}
          </div>
          {action ? <div className="shrink-0">{action}</div> : null}
        </div>
      ) : null}

      <div className="homie-row-luminous divide-y divide-hairline overflow-hidden rounded-lg">
        {children}
      </div>
    </section>
  );
}

export interface SettingRowProps {
  icon?: ReactNode;
  label: string;
  description?: string;
  children: ReactNode;
  className?: string;
}

/**
 * Clean single horizontal row inside a `SectionGroup` with optional icon badge & concise hint.
 */
export function SettingRow({ icon, label, description, children, className }: SettingRowProps) {
  return (
    <div
      className={cn(
        'flex items-center justify-between gap-4 px-4 py-3 transition-colors hover:bg-wash',
        className,
      )}
    >
      <div className="flex min-w-0 items-center gap-3">
        {icon ? (
          <span className="flex h-7 w-7 shrink-0 items-center justify-center rounded-sm bg-wash text-secondary">
            {icon}
          </span>
        ) : null}
        <div className="min-w-0">
          <p className="truncate text-sm font-medium text-primary">{label}</p>
          {description ? (
            <p className="mt-0.5 truncate text-2xs text-muted">{description}</p>
          ) : null}
        </div>
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}
