import type { InputHTMLAttributes } from 'react';
import { cn } from '@/design/cn';

export type InputProps = InputHTMLAttributes<HTMLInputElement>;

export function Input({ className, ...props }: InputProps) {
  return (
    <input
      className={cn(
        'h-8 w-full rounded-sm bg-wash px-3 text-xs text-primary placeholder:text-muted outline-none transition-[background-color,box-shadow] focus:bg-floating focus:shadow-float disabled:cursor-not-allowed disabled:opacity-45',
        className,
      )}
      {...props}
    />
  );
}
