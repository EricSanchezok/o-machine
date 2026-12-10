import { cn } from '@/design/cn';

export interface SkeletonProps {
  className?: string;
}

/** Soft tokenized loading skeleton block with zero harsh border clutter. */
export function Skeleton({ className }: SkeletonProps) {
  return <div aria-hidden="true" className={cn('animate-pulse rounded-sm bg-wash', className)} />;
}
