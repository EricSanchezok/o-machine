import type { TextareaHTMLAttributes } from 'react';
import { cn } from '@/design/cn';

export type TextareaProps = TextareaHTMLAttributes<HTMLTextAreaElement>;

/**
 * Shared tokenized borderless multiline input aligned with `Input` and `Select`.
 */
export function Textarea({ className, ...props }: TextareaProps) {
  return (
    <textarea
      className={cn(
        'homie-scroll w-full resize-none rounded-sm bg-wash px-3 py-2 text-xs text-primary placeholder:text-muted outline-none transition-[background-color,box-shadow] focus:bg-floating focus:shadow-float disabled:cursor-not-allowed disabled:opacity-45',
        className,
      )}
      {...props}
    />
  );
}
