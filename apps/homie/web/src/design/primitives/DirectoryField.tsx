import { useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { cn } from '@/design/cn';
import { FolderIcon, FolderOpenIcon } from '@/design/icons';

export interface DirectoryFieldProps {
  id?: string;
  value: string;
  onChange: (dir: string) => void;
  placeholder?: string;
  dialogTitle?: string;
  actionLabel?: string;
  disabled?: boolean;
  className?: string;
}

/**
 * Clickable native OS directory picker field (`tauri-plugin-dialog`) replacing raw text inputs
 * whenever selecting local filesystem directories across Homie.
 */
export function DirectoryField({
  id,
  value,
  onChange,
  placeholder = '选择文件夹…',
  dialogTitle = '选择文件夹',
  actionLabel = '更改',
  disabled = false,
  className,
}: DirectoryFieldProps) {
  const [picking, setPicking] = useState(false);

  async function handlePick() {
    if (disabled || picking) return;
    setPicking(true);
    try {
      const picked = await homieBridge.pickDirectory({
        title: dialogTitle,
        defaultPath: value.trim() || undefined,
      });
      if (picked) {
        onChange(picked);
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setPicking(false);
    }
  }

  const hasValue = value.trim().length > 0;

  return (
    <button
      id={id}
      type="button"
      disabled={disabled || picking}
      title={hasValue ? value : placeholder}
      onClick={() => void handlePick()}
      className={cn(
        'flex h-9 w-full items-center justify-between gap-2.5 rounded-md bg-wash px-3 text-left transition-colors outline-none',
        disabled ? 'cursor-not-allowed opacity-60' : 'cursor-pointer hover:bg-wash-hover',
        className,
      )}
    >
      <span className="flex min-w-0 flex-1 items-center gap-2">
        {hasValue ? (
          <FolderIcon className="h-3.5 w-3.5 shrink-0 text-accent" />
        ) : (
          <FolderOpenIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
        )}
        <span
          className={cn(
            'truncate',
            hasValue ? 'font-mono text-xs text-primary' : 'text-xs text-muted',
          )}
        >
          {hasValue ? value : placeholder}
        </span>
      </span>
      {!disabled ? (
        <span className="shrink-0 text-2xs font-medium text-secondary whitespace-nowrap">
          {picking ? '打开中…' : hasValue ? actionLabel : '选择'}
        </span>
      ) : null}
    </button>
  );
}
