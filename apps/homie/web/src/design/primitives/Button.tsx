import { cva, type VariantProps } from 'class-variance-authority';
import { type HTMLMotionProps, motion } from 'motion/react';
import { cn } from '@/design/cn';
import { SPRING_SNAPPY } from '@/design/motion';

const buttonVariants = cva(
  'inline-flex cursor-pointer items-center justify-center gap-1.5 rounded-pill font-medium transition-colors outline-none select-none focus-visible:ring-2 focus-visible:ring-accent disabled:pointer-events-none disabled:opacity-45',
  {
    variants: {
      variant: {
        primary: 'homie-tactile-accent text-accent-fg hover:brightness-105',
        soft: 'homie-row-luminous text-primary hover:bg-wash-hover',
        ghost: 'bg-transparent text-secondary hover:bg-wash hover:text-primary',
        danger: 'bg-err-wash text-err hover:bg-wash-hover',
      },
      size: {
        sm: 'h-7 px-3 text-xs',
        md: 'h-8 px-3.5 text-sm',
        lg: 'h-9 px-4 text-base',
      },
    },
    defaultVariants: {
      variant: 'soft',
      size: 'md',
    },
  },
);

export interface ButtonProps
  extends Omit<HTMLMotionProps<'button'>, 'children'>,
    VariantProps<typeof buttonVariants> {
  children?: React.ReactNode;
}

export function Button({ className, variant, size, type = 'button', ...props }: ButtonProps) {
  return (
    <motion.button
      type={type}
      whileTap={{ scale: 0.96 }}
      transition={SPRING_SNAPPY}
      className={cn(buttonVariants({ variant, size }), className)}
      {...props}
    />
  );
}
