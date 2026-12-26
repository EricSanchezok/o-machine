import { useEffect, useEffectEvent } from 'react';
import { homieBridge } from '@/bridge/client';
import type { ExtensionSignalEvent } from '@/bridge/generated';
import { sameSession } from '@/bridge/machineScope';
import { useHomieStore } from '@/bridge/store';
import { newSignals } from '@/features/extensions/signals';

/**
 * Invokes a Control Plane `<namespace>.<action>` RPC on an installed extension and decodes
 * its structured JSON response. Undefined request properties are stripped by `JSON.stringify`,
 * matching `#[serde(deny_unknown_fields)]` contracts across O-Machine extensions.
 */
export async function callExtensionJson<TRes, TReq = Record<string, unknown>>(
  namespace: string,
  action: string,
  payload?: TReq,
): Promise<TRes> {
  const res = await homieBridge.callExtensionControl({
    namespace,
    action,
    payloadJson: JSON.stringify(payload ?? {}),
  });
  const text = res.payloadJson.trim();
  if (!text) return {} as TRes;
  return JSON.parse(text) as TRes;
}

// Observe the store at ingestion rather than the last item of a React render.
// Zero delay delivers each event. Refreshes coalesce within a bounded window
// so unrelated traffic and busy devices cannot indefinitely postpone them.
export function useExtensionSignalRefresh(
  namespaces: string | readonly string[] | null,
  onSignal: (signal: ExtensionSignalEvent) => void,
  delayMs = 250,
): void {
  const notify = useEffectEvent(onSignal);
  // Service order may change on a catalog refresh. Keep a pending refresh
  // unless the actual set of subscribed instances changes.
  const filter =
    typeof namespaces === 'string' ? namespaces : [...new Set(namespaces)].sort().join('\0');
  useEffect(() => {
    if (!filter) return;
    const selected = new Set(filter.split('\0'));
    let timer: number | undefined;
    const unsubscribe = useHomieStore.subscribe((current, previous) => {
      if (!sameSession(current.machine, previous.machine)) {
        window.clearTimeout(timer);
        timer = undefined;
        return;
      }
      const incoming = newSignals(
        previous.extensions.recentSignals,
        current.extensions.recentSignals,
        selected,
      );
      for (const signal of incoming) {
        if (delayMs === 0) {
          notify(signal);
        } else if (timer === undefined) {
          timer = window.setTimeout(() => {
            timer = undefined;
            notify(signal);
          }, delayMs);
        }
      }
    });
    return () => {
      unsubscribe();
      window.clearTimeout(timer);
    };
  }, [filter, delayMs]);
}
