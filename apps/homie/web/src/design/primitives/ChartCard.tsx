import type { ReactNode } from 'react';
import { cn } from '@/design/cn';

export interface StatCardProps {
  label: string;
  value: string;
  sublabel?: string;
  icon?: ReactNode;
  progress?: number;
  className?: string;
}

/** Compact KPI metric tile using tabular numerals and luminous chamfered framing. */
export function StatCard({ label, value, sublabel, icon, progress, className }: StatCardProps) {
  const clampedProgress =
    progress !== undefined ? Math.max(0, Math.min(100, Math.round(progress))) : undefined;
  return (
    <div
      className={cn('homie-row-luminous flex flex-col justify-between rounded-lg p-3.5', className)}
    >
      <div className="flex items-center justify-between gap-2">
        <span className="text-2xs font-medium text-muted">{label}</span>
        {icon ? <span className="text-secondary">{icon}</span> : null}
      </div>
      <div className="mt-2">
        <p className="font-mono text-lg font-semibold tracking-tight text-primary tabular-nums">
          {value}
        </p>
        {sublabel ? <p className="mt-0.5 truncate text-2xs text-muted">{sublabel}</p> : null}
      </div>
      {clampedProgress !== undefined ? (
        <div className="mt-2.5 h-1.5 w-full overflow-hidden rounded-pill bg-wash">
          <div
            className="h-full rounded-pill bg-accent transition-all"
            style={{ width: `${clampedProgress}%` }}
          />
        </div>
      ) : null}
    </div>
  );
}

export interface ChartCardProps {
  title: string;
  subtitle?: string;
  legend?: readonly { label: string; colorClass: string }[];
  children: ReactNode;
  className?: string;
}

/** Tokenized container card for Recharts visualizations with matching legend swatches. */
export function ChartCard({ title, subtitle, legend, children, className }: ChartCardProps) {
  return (
    <div className={cn('homie-row-luminous rounded-lg p-4', className)}>
      <div className="mb-3 flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0">
          <h3 className="text-xs font-semibold text-primary">{title}</h3>
          {subtitle ? <p className="mt-0.5 text-2xs text-muted">{subtitle}</p> : null}
        </div>
        {legend && legend.length > 0 ? (
          <div className="flex flex-wrap items-center gap-3">
            {legend.map((item) => (
              <span
                key={item.label}
                className="inline-flex items-center gap-1.5 text-2xs text-secondary"
              >
                <span className={cn('h-2 w-2 rounded-pill', item.colorClass)} />
                <span>{item.label}</span>
              </span>
            ))}
          </div>
        ) : null}
      </div>
      <div className="h-[190px] w-full select-none">{children}</div>
    </div>
  );
}

export interface ChartTooltipItem {
  name?: string | number;
  value?: string | number;
  color?: string;
}

export interface TokenizedChartTooltipProps {
  active?: boolean;
  label?: string | number;
  payload?: readonly ChartTooltipItem[];
  formatValue?: (val: number, name: string) => string;
}

/** Custom Recharts tooltip styled strictly with Homie's tactile popover tokens. */
export function TokenizedChartTooltip({
  active,
  label,
  payload,
  formatValue,
}: TokenizedChartTooltipProps) {
  if (!active || !payload || payload.length === 0) return null;
  return (
    <div className="homie-tactile min-w-[140px] space-y-1 rounded-md px-3 py-2 text-2xs">
      {label !== undefined ? <p className="font-medium text-primary">{String(label)}</p> : null}
      <div className="space-y-0.5">
        {payload.map((entry) => {
          const name = String(entry.name ?? '');
          const num = typeof entry.value === 'number' ? entry.value : Number(entry.value ?? 0);
          const formatted = formatValue
            ? formatValue(Number.isFinite(num) ? num : 0, name)
            : Number.isFinite(num)
              ? num.toLocaleString()
              : String(entry.value ?? '');
          return (
            <div key={name} className="flex items-center justify-between gap-3">
              <span className="inline-flex items-center gap-1.5 text-secondary">
                <span
                  className="h-1.5 w-1.5 rounded-pill"
                  style={{ background: entry.color ?? 'var(--chart-1)' }}
                />
                <span>{name}</span>
              </span>
              <span className="font-mono font-medium text-primary tabular-nums">{formatted}</span>
            </div>
          );
        })}
      </div>
    </div>
  );
}
