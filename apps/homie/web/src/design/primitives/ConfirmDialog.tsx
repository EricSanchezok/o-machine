import { type ReactNode, useEffect, useState } from 'react';
import { cn } from '@/design/cn';
import { Button } from '@/design/primitives/Button';
import { Dialog } from '@/design/primitives/Dialog';

export interface ConfirmDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description?: string;
  children?: ReactNode;
  confirmLabel: string;
  cancelLabel?: string;
  tone?: 'danger' | 'primary';
  busy?: boolean;
  busyLabel?: string;
  onConfirm: () => void | Promise<void>;
}

/**
 * Standard single-track confirmation modal for destructive or state-discarding actions triggered
 * from primary views and overflow menus (never stacked inside another open dialog or sheet).
 */
export function ConfirmDialog({
  open,
  onOpenChange,
  title,
  description,
  children,
  confirmLabel,
  cancelLabel = '取消',
  tone = 'danger',
  busy = false,
  busyLabel,
  onConfirm,
}: ConfirmDialogProps) {
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next && busy) return;
        onOpenChange(next);
      }}
      title={title}
      description={description}
      className="w-[min(380px,calc(100%-32px))]"
      footer={
        <>
          <Button variant="ghost" size="sm" disabled={busy} onClick={() => onOpenChange(false)}>
            {cancelLabel}
          </Button>
          <Button variant={tone} size="sm" disabled={busy} onClick={() => void onConfirm()}>
            {busy ? (busyLabel ?? '处理中…') : confirmLabel}
          </Button>
        </>
      }
    >
      {children}
    </Dialog>
  );
}

export interface InlineConfirmProps {
  /** Idle trigger rendered before arming confirmation; invoke `arm()` on click. */
  trigger: (arm: () => void) => ReactNode;
  confirmLabel: string;
  cancelLabel?: string;
  busy?: boolean;
  busyLabel?: string;
  /** Optional identity token that disarms confirmation whenever the inspected target changes. */
  resetKey?: string | number | null;
  onConfirm: () => void | Promise<void>;
  className?: string;
}

/**
 * Compact two-step inline confirmation for destructive actions inside an already-open `Dialog`
 * or right-slide `Sheet`, avoiding stacked modal backdrops while keeping every irreversible click guarded.
 */
export function InlineConfirm({
  trigger,
  confirmLabel,
  cancelLabel = '取消',
  busy = false,
  busyLabel,
  resetKey,
  onConfirm,
  className,
}: InlineConfirmProps) {
  const [armed, setArmed] = useState(false);

  useEffect(() => {
    void resetKey;
    setArmed(false);
  }, [resetKey]);

  if (!armed) {
    return <>{trigger(() => setArmed(true))}</>;
  }

  return (
    <div className={cn('inline-flex items-center gap-1.5', className)}>
      <Button variant="ghost" size="sm" disabled={busy} onClick={() => setArmed(false)}>
        {cancelLabel}
      </Button>
      <Button
        variant="danger"
        size="sm"
        disabled={busy}
        onClick={async () => {
          try {
            await onConfirm();
          } finally {
            setArmed(false);
          }
        }}
      >
        {busy ? (busyLabel ?? '处理中…') : confirmLabel}
      </Button>
    </div>
  );
}
