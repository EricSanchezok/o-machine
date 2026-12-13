import { cn } from '@/design/cn';

export interface FilterChipOption<T extends string> {
  value: T;
  label: string;
  count?: number;
}

export interface FilterChipsProps<T extends string> {
  value: T;
  onValueChange: (value: T) => void;
  options: readonly FilterChipOption<T>[];
  size?: 'sm' | 'xs';
  className?: string;
}

/**
 * Tactile single-select filter pill row shared across extension views (banks, statuses, kinds).
 * Strictly zero focus rings (`verify-ui` Rule 7).
 */
export function FilterChips<T extends string>({
  value,
  onValueChange,
  options,
  size = 'sm',
  className,
}: FilterChipsProps<T>) {
  return (
    <div className={cn('flex flex-wrap items-center gap-1.5', className)}>
      {options.map((opt) => {
        const active = opt.value === value;
        return (
          <button
            key={opt.value}
            type="button"
            aria-pressed={active}
            onClick={() => onValueChange(opt.value)}
            className={cn(
              'inline-flex cursor-pointer items-center gap-1.5 rounded-pill font-medium transition-colors outline-none',
              size === 'xs' ? 'px-2.5 py-0.5 text-2xs' : 'px-3 py-1 text-xs',
              active
                ? 'homie-tactile-accent text-accent-fg'
                : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
            )}
          >
            <span className="max-w-[160px] truncate">{opt.label}</span>
            {opt.count !== undefined ? (
              <span
                className={cn(
                  'font-mono text-2xs tabular-nums',
                  active ? 'text-accent-fg/80' : 'text-muted',
                )}
              >
                {opt.count}
              </span>
            ) : null}
          </button>
        );
      })}
    </div>
  );
}
