import { Select as BaseSelect } from '@base-ui/react/select';
import { useContext } from 'react';
import { cn } from '@/design/cn';
import { CaretDownIcon, CheckIcon } from '@/design/icons';
import { DialogLayerContext } from './dialogLayer';

export interface SelectOption<T extends string = string> {
  value: T;
  label: string;
  description?: string;
}

export interface SelectProps<T extends string = string> {
  value: T;
  onValueChange: (value: T) => void;
  options: readonly SelectOption<T>[];
  placeholder?: string;
  disabled?: boolean;
  label?: string;
  align?: 'start' | 'center' | 'end';
  className?: string;
}

/**
 * Accessible Base UI tactile dropdown select strictly bound to Homie's semantic surface tokens.
 */
export function Select<T extends string = string>({
  value,
  onValueChange,
  options,
  placeholder = '请选择…',
  disabled = false,
  label,
  align = 'start',
  className,
}: SelectProps<T>) {
  const layer = useContext(DialogLayerContext);
  const selected = options.find((opt) => opt.value === value);

  return (
    <BaseSelect.Root
      value={value}
      disabled={disabled}
      onValueChange={(next) => {
        if (typeof next === 'string') {
          onValueChange(next as T);
        }
      }}
    >
      <BaseSelect.Trigger
        aria-label={label}
        className={cn(
          'inline-flex h-8 min-w-0 max-w-full cursor-pointer items-center justify-between gap-2 rounded-sm bg-wash px-3 text-xs font-medium text-primary transition-colors outline-none hover:bg-wash-hover focus:bg-elevated focus:shadow-float disabled:pointer-events-none disabled:opacity-45',
          className,
        )}
      >
        <span className="truncate">{selected?.label ?? placeholder}</span>
        <CaretDownIcon className="h-3 w-3 shrink-0 text-muted" />
      </BaseSelect.Trigger>

      <BaseSelect.Portal>
        <BaseSelect.Positioner
          sideOffset={6}
          align={align}
          collisionPadding={8}
          className={layer === 'elevated' ? 'z-80' : 'z-60'}
        >
          <BaseSelect.Popup className="homie-tactile min-w-[168px] max-w-[280px] origin-(--transform-origin) rounded-md p-1 outline-none transition-[transform,opacity] duration-150 ease-out data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
            <BaseSelect.List className="homie-scroll max-h-60 space-y-0.5 overflow-y-auto">
              {options.map((opt) => (
                <BaseSelect.Item
                  key={opt.value}
                  value={opt.value}
                  className={cn(
                    'flex cursor-pointer items-center justify-between gap-2 rounded-sm px-2.5 py-1.5 text-xs text-secondary transition-colors outline-none',
                    'data-[highlighted]:bg-wash-hover data-[highlighted]:text-primary data-[selected]:bg-accent-wash data-[selected]:font-medium data-[selected]:text-primary',
                  )}
                >
                  <div className="min-w-0">
                    <BaseSelect.ItemText className="block truncate">
                      {opt.label}
                    </BaseSelect.ItemText>
                    {opt.description ? (
                      <span className="block truncate text-2xs text-muted">{opt.description}</span>
                    ) : null}
                  </div>
                  <BaseSelect.ItemIndicator className="shrink-0 text-accent">
                    <CheckIcon className="h-3.5 w-3.5" />
                  </BaseSelect.ItemIndicator>
                </BaseSelect.Item>
              ))}
            </BaseSelect.List>
          </BaseSelect.Popup>
        </BaseSelect.Positioner>
      </BaseSelect.Portal>
    </BaseSelect.Root>
  );
}
