import { Dialog as BaseDialog } from '@base-ui/react/dialog';
import type { KeyboardEventHandler, ReactNode } from 'react';
import { cn } from '@/design/cn';
import { CloseIcon } from '@/design/icons';
import { IconButton } from '@/design/primitives/IconButton';
import { type DialogLayer, DialogLayerContext } from './dialogLayer';

export interface DialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description?: string;
  /** Optional pinned sub-header content (e.g. sheet tabs) rendered inside the sticky header. */
  headerExtra?: ReactNode;
  closeLabel?: string;
  children?: ReactNode;
  footer?: ReactNode;
  /** `modal` renders centered; `sheet` slides cleanly from the right edge of Panel. */
  variant?: 'modal' | 'sheet';
  finalFocus?: () => HTMLElement | null;
  onKeyDownCapture?: KeyboardEventHandler<HTMLDivElement>;
  /** `elevated` lifts backdrop & popup cleanly above an open sheet (e.g. media lightbox). */
  layer?: DialogLayer;
  className?: string;
}

/**
 * Accessible Base UI Dialog / Right-Side Sheet with backdrop scrim and automatic `role="dialog"`
 * so `PanelSurface`'s Escape handler cleanly closes overlays before hiding the OS window.
 */
export function Dialog({
  open,
  onOpenChange,
  title,
  description,
  headerExtra,
  closeLabel = '关闭',
  children,
  footer,
  variant = 'modal',
  layer = 'default',
  finalFocus,
  onKeyDownCapture,
  className,
}: DialogProps) {
  const hasBody =
    children !== null && children !== undefined && children !== false && children !== '';

  return (
    <BaseDialog.Root open={open} onOpenChange={onOpenChange}>
      <DialogLayerContext value={layer}>
        <BaseDialog.Portal>
          <BaseDialog.Backdrop
            className={cn(
              'fixed inset-0 bg-scrim transition-opacity duration-150 ease-out data-[ending-style]:opacity-0 data-[starting-style]:opacity-0',
              layer === 'elevated' ? 'z-60' : 'z-40',
            )}
          />
          <BaseDialog.Popup
            finalFocus={finalFocus}
            onKeyDownCapture={onKeyDownCapture}
            className={cn(
              'homie-tactile fixed flex flex-col overflow-hidden outline-none transition-[transform,opacity] duration-150 ease-out',
              layer === 'elevated' ? 'z-70 bg-elevated' : 'z-50',
              variant === 'sheet'
                ? 'top-3 right-3 bottom-3 w-[min(440px,calc(100%-24px))] rounded-lg data-[ending-style]:translate-x-4 data-[ending-style]:opacity-0 data-[starting-style]:translate-x-4 data-[starting-style]:opacity-0'
                : 'top-1/2 left-1/2 max-h-[calc(100%-40px)] w-[min(480px,calc(100%-32px))] -translate-x-1/2 -translate-y-1/2 rounded-lg data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0',
              className,
            )}
          >
            <div className={cn('shrink-0 px-5 py-3.5', hasBody && 'border-b border-hairline')}>
              <div className="flex items-start justify-between gap-3">
                <div className="min-w-0">
                  <BaseDialog.Title className="truncate text-sm font-semibold text-primary">
                    {title}
                  </BaseDialog.Title>
                  {description ? (
                    <BaseDialog.Description className="mt-0.5 text-2xs text-muted">
                      {description}
                    </BaseDialog.Description>
                  ) : null}
                </div>
                <IconButton
                  label={closeLabel}
                  tooltipSide="left"
                  onClick={() => onOpenChange(false)}
                  className="h-7 w-7 shrink-0"
                >
                  <CloseIcon className="h-3.5 w-3.5" />
                </IconButton>
              </div>
              {headerExtra ? <div className="mt-3">{headerExtra}</div> : null}
            </div>

            {hasBody ? (
              <div className="homie-scroll min-h-0 flex-1 overflow-y-auto px-5 py-4">
                {children}
              </div>
            ) : null}

            {footer ? (
              <div className="flex shrink-0 items-center justify-end gap-2 border-t border-hairline px-5 py-3">
                {footer}
              </div>
            ) : null}
          </BaseDialog.Popup>
        </BaseDialog.Portal>
      </DialogLayerContext>
    </BaseDialog.Root>
  );
}
