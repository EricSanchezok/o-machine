import { useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';

/**
 * Copies `text` to the OS clipboard with optional success toast and uniform failure feedback.
 */
export async function copyToClipboard(text: string, successMessage?: string): Promise<boolean> {
  if (!text) return false;
  try {
    await navigator.clipboard.writeText(text);
    if (successMessage) {
      toast.success(successMessage);
    }
    return true;
  } catch {
    toast.error('复制失败');
    return false;
  }
}

/**
 * Shared clipboard copy hook with auto-resetting visual confirmation (`copied`) and safe unmount
 * timeout cleanup.
 */
export function useCopyFeedback(resetMs = 1_400): {
  copied: boolean;
  copy: (text: string, successMessage?: string) => Promise<boolean>;
} {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
    };
  }, []);

  const copy = useCallback(
    async (text: string, successMessage?: string) => {
      const ok = await copyToClipboard(text, successMessage);
      if (ok) {
        setCopied(true);
        if (timerRef.current !== null) {
          window.clearTimeout(timerRef.current);
        }
        timerRef.current = window.setTimeout(() => {
          timerRef.current = null;
          setCopied(false);
        }, resetMs);
      }
      return ok;
    },
    [resetMs],
  );

  return { copied, copy };
}
