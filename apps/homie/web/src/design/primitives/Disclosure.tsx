import { type ReactNode, useState } from 'react';
import { cn } from '@/design/cn';
import { CaretDownIcon } from '@/design/icons';

/** Keep optional diagnostics out of the reading path and mount expensive charts on demand. */
export function Disclosure({ title, children }: { title: string; children: ReactNode }) {
  const [expanded, setExpanded] = useState(false);
  return (
    <div className="space-y-2">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}
        className="flex min-h-9 w-full cursor-pointer items-center justify-between gap-2 rounded-md px-2 text-left text-xs font-medium text-secondary transition-colors hover:bg-wash hover:text-primary"
      >
        {title}
        <CaretDownIcon
          aria-hidden="true"
          className={cn(
            'h-3.5 w-3.5 transition-transform motion-reduce:transition-none',
            expanded && 'rotate-180',
          )}
        />
      </button>
      {expanded ? children : null}
    </div>
  );
}
