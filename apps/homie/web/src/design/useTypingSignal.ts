import { useCallback, useEffect, useRef } from 'react';

const TYPING_IDLE_RESET_MS = 1_600;

/**
 * Shared debounced typing-activity publisher used by `ChatComposer` and `PetMiniComposer`,
 * guaranteeing clean `false` reset on blur, submit, idle timeout, and component unmount.
 */
export function useTypingSignal(
  onTypingChange: (active: boolean) => void,
): (active: boolean) => void {
  const activeRef = useRef(false);
  const timerRef = useRef<number | null>(null);
  const callbackRef = useRef(onTypingChange);
  callbackRef.current = onTypingChange;

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
      if (activeRef.current) {
        activeRef.current = false;
        callbackRef.current(false);
      }
    };
  }, []);

  return useCallback((active: boolean) => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    if (activeRef.current !== active) {
      activeRef.current = active;
      callbackRef.current(active);
    }
    if (active) {
      timerRef.current = window.setTimeout(() => {
        timerRef.current = null;
        if (activeRef.current) {
          activeRef.current = false;
          callbackRef.current(false);
        }
      }, TYPING_IDLE_RESET_MS);
    }
  }, []);
}
