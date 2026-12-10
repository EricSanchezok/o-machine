import { Switch as BaseSwitch } from '@base-ui/react/switch';
import { motion } from 'motion/react';
import { cn } from '@/design/cn';
import { SPRING_SNAPPY } from '@/design/motion';

export interface SwitchProps {
  checked: boolean;
  onCheckedChange: (checked: boolean) => void;
  disabled?: boolean;
  label: string;
  className?: string;
}

export function Switch({
  checked,
  onCheckedChange,
  disabled = false,
  label,
  className,
}: SwitchProps) {
  return (
    <BaseSwitch.Root
      aria-label={label}
      checked={checked}
      disabled={disabled}
      onCheckedChange={onCheckedChange}
      className={cn(
        'inline-flex h-6 w-10 shrink-0 cursor-pointer items-center rounded-pill p-0.5 transition-colors outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:cursor-not-allowed disabled:opacity-45',
        checked ? 'justify-end bg-accent' : 'justify-start bg-wash-hover',
        className,
      )}
    >
      <BaseSwitch.Thumb
        render={
          <motion.span
            layout
            transition={SPRING_SNAPPY}
            className="block h-5 w-5 rounded-pill bg-thumb shadow-float"
          />
        }
      />
    </BaseSwitch.Root>
  );
}
