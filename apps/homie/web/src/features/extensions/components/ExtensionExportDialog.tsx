import { type ReactNode, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useCopyFeedback } from '@/design/clipboard';
import { cn } from '@/design/cn';
import { CheckIcon, CopyIcon } from '@/design/icons';
import { Button, Dialog, Skeleton } from '@/design/primitives';

export interface ExtensionExportPayload {
  content: string;
  description?: string;
}

export interface ExtensionExportDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description?: string;
  controls?: ReactNode;
  load: () => Promise<ExtensionExportPayload | null>;
  reloadKey: string;
  emptyPlaceholder?: string;
  copyLabel?: string;
  copySuccessMessage?: string;
  wrapText?: boolean;
}

/**
 * Shared export preview modal used across MCP, Memory, and Scheduler views.
 * Handles monotonic request cancellation, unmount safety, cold-load skeleton, and clipboard copy.
 */
export function ExtensionExportDialog({
  open,
  onOpenChange,
  title,
  description,
  controls,
  load,
  reloadKey,
  emptyPlaceholder = '暂无可导出内容',
  copyLabel = '复制内容',
  copySuccessMessage = '已复制',
  wrapText = false,
}: ExtensionExportDialogProps) {
  const [loading, setLoading] = useState(false);
  const [payload, setPayload] = useState<ExtensionExportPayload | null>(null);
  const { copied, copy } = useCopyFeedback(1_600);

  const loadRef = useRef(load);
  loadRef.current = load;
  const reqIdRef = useRef(0);

  useEffect(() => {
    if (!open) return;
    void reloadKey;
    const reqId = ++reqIdRef.current;
    setLoading(true);
    void loadRef
      .current()
      .then((res) => {
        if (reqId !== reqIdRef.current) return;
        setPayload(res);
      })
      .catch((err) => {
        if (reqId !== reqIdRef.current) return;
        toast.error(formatBridgeError(err));
      })
      .finally(() => {
        if (reqId === reqIdRef.current) {
          setLoading(false);
        }
      });
    return () => {
      reqIdRef.current += 1;
    };
  }, [open, reloadKey]);

  const content = payload?.content ?? '';
  const resolvedDescription = payload?.description ?? description;

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={title}
      description={resolvedDescription}
      className="w-[min(560px,calc(100%-32px))]"
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={() => onOpenChange(false)}>
            关闭
          </Button>
          <Button
            variant="primary"
            size="sm"
            disabled={loading || !content}
            onClick={() => void copy(content, copySuccessMessage)}
          >
            {copied ? <CheckIcon className="h-3.5 w-3.5" /> : <CopyIcon className="h-3.5 w-3.5" />}
            <span>{copied ? '已复制' : copyLabel}</span>
          </Button>
        </>
      }
    >
      <div className="space-y-3.5">
        {controls}

        {loading && !payload ? (
          <Skeleton className="h-52 w-full rounded-md" />
        ) : (
          <pre
            className={cn(
              'homie-scroll max-h-72 overflow-auto rounded-md bg-wash p-3.5 font-mono text-2xs leading-relaxed text-primary',
              wrapText && 'whitespace-pre-wrap',
            )}
          >
            {content || emptyPlaceholder}
          </pre>
        )}
      </div>
    </Dialog>
  );
}
