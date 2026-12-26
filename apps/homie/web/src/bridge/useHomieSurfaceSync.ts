import { useEffect, useState } from 'react';
import type { HomieSurfaceKind } from '@/bridge/sessionActions';
import { useHomieStore } from '@/bridge/store';
import { clearAttachmentSession } from '@/design/attachmentPreview';

export function useHomieSurfaceSync(surface: HomieSurfaceKind) {
  const hydrate = useHomieStore((s) => s.hydrate);
  const subscribe = useHomieStore((s) => s.subscribe);
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    let cleanup: (() => void) | undefined;
    let timer: number | undefined;
    let failures = 0;

    async function connect() {
      try {
        const unlisten = await subscribe(surface);
        if (signal.aborted) {
          unlisten();
          return;
        }
        cleanup = unlisten;
        await hydrate(surface, signal);
        if (!signal.aborted) setFailed(false);
      } catch {
        if (signal.aborted) return;
        cleanup?.();
        cleanup = undefined;
        setFailed(true);
        // The tray and pet have no room for a recovery button.
        timer = window.setTimeout(connect, Math.min(30_000, 1000 * 2 ** Math.min(failures++, 5)));
      }
    }

    void attempt;
    void connect();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
      cleanup?.();
      clearAttachmentSession();
    };
  }, [hydrate, subscribe, surface, attempt]);

  return { failed, retry: () => setAttempt((value) => value + 1) };
}
