import { ScrollArea as BaseScrollArea } from '@base-ui/react/scroll-area';
import type { ReactNode, Ref, UIEventHandler } from 'react';
import { cn } from '@/design/cn';

export interface ScrollAreaProps {
  className?: string;
  viewportClassName?: string;
  feathered?: boolean;
  viewportRef?: Ref<HTMLDivElement>;
  onScroll?: UIEventHandler<HTMLDivElement>;
  children: ReactNode;
}

export function ScrollArea({
  className,
  viewportClassName,
  feathered = true,
  viewportRef,
  onScroll,
  children,
}: ScrollAreaProps) {
  return (
    <BaseScrollArea.Root className={cn('relative overflow-hidden', className)}>
      <BaseScrollArea.Viewport
        ref={viewportRef}
        onScroll={onScroll}
        className={cn(
          'homie-scroll h-full w-full outline-none',
          feathered && 'feather-scroll',
          viewportClassName,
        )}
      >
        {children}
      </BaseScrollArea.Viewport>
    </BaseScrollArea.Root>
  );
}
