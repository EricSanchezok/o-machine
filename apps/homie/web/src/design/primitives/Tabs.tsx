import { Tabs as BaseTabs } from '@base-ui/react/tabs';
import type { ReactNode } from 'react';
import { cn } from '@/design/cn';

export interface TabOption<T extends string> {
  value: T;
  label: string;
  icon?: ReactNode;
  badge?: ReactNode;
}

export interface SegmentedTabsProps<T extends string> {
  value: T;
  onValueChange: (value: T) => void;
  options: readonly TabOption<T>[];
  disabled?: boolean;
  className?: string;
}

/**
 * Accessible Base UI segmented pill tabs styled with Homie's tactile ceramic/glass indicator.
 */
export function SegmentedTabs<T extends string>({
  value,
  onValueChange,
  options,
  disabled = false,
  className,
}: SegmentedTabsProps<T>) {
  return (
    <BaseTabs.Root
      value={value}
      onValueChange={(next) => {
        if (typeof next === 'string') {
          onValueChange(next as T);
        }
      }}
      className={className}
    >
      <BaseTabs.List className="relative inline-flex items-center gap-0.5 rounded-pill bg-wash p-0.5">
        {options.map((opt) => {
          const active = opt.value === value;
          return (
            <BaseTabs.Tab
              disabled={disabled}
              key={opt.value}
              value={opt.value}
              className={cn(
                'relative z-10 inline-flex cursor-pointer items-center gap-1.5 rounded-pill px-3 py-1 text-xs font-medium transition-colors outline-none',
                active ? 'homie-tactile text-primary' : 'text-muted hover:text-primary',
              )}
            >
              {opt.icon ? <span className="shrink-0">{opt.icon}</span> : null}
              <span>{opt.label}</span>
              {opt.badge ? <span className="shrink-0">{opt.badge}</span> : null}
            </BaseTabs.Tab>
          );
        })}
      </BaseTabs.List>
    </BaseTabs.Root>
  );
}
