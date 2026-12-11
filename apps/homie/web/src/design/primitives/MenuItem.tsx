import type { ButtonHTMLAttributes, ReactNode } from 'react';
import { cn } from '@/design/cn';

export interface MenuItemProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  icon?: ReactNode;
  tone?: 'default' | 'danger';
}

/**
 * Shared tactile overflow-menu action item for `Popover` menus across Panel and Extension views.
 */
export function MenuItem({
  icon,
  tone = 'default',
  className,
  children,
  type = 'button',
  ...props
}: MenuItemProps) {
  return (
    <button
      type={type}
      className={cn(
        'flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs transition-colors outline-none disabled:pointer-events-none disabled:opacity-45',
        tone === 'danger'
          ? 'text-err hover:bg-err-wash'
          : 'text-secondary hover:bg-wash-hover hover:text-primary',
        className,
      )}
      {...props}
    >
      {icon ? <span className="shrink-0">{icon}</span> : null}
      <span className="min-w-0 flex-1 truncate">{children}</span>
    </button>
  );
}
