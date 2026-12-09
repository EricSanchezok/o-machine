import { ScrollArea as BaseScrollArea } from '@base-ui/react/scroll-area';
import type { ReactNode } from 'react';
import { cn } from '@/design/cn';

export interface ScrollAreaProps {
  className?: string;
  viewportClassName?: string;
  children: ReactNode;
}

export function ScrollArea({ className, viewportClassName, children }: ScrollAreaProps) {
  return (
    <BaseScrollArea.Root className={cn('relative overflow-hidden', className)}>
      <BaseScrollArea.Viewport className={cn('h-full w-full outline-none', viewportClassName)}>
        {children}
      </BaseScrollArea.Viewport>
      <BaseScrollArea.Scrollbar
        orientation="vertical"
        className="flex w-2 touch-none p-0.5 select-none"
      >
        <BaseScrollArea.Thumb className="relative flex-1 rounded-full bg-border-strong" />
      </BaseScrollArea.Scrollbar>
    </BaseScrollArea.Root>
  );
}
