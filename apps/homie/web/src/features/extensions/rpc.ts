import { useEffect, useRef } from 'react';
import { homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';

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

/**
 * Silently triggers a debounced refresh callback whenever a new live `Signal::Custom` matching
 * `signalPrefixes` (e.g. `"memory."` or `["workspace.", "ws-homie-..."]`) arrives on `WS /v1/signal`.
 * Skips signals that were already buffered prior to mount so initial loads never double-fire.
 */
export function useExtensionSignalRefresh(
  signalPrefixes: string | readonly string[],
  onSignal: () => void,
  debounceMs = 250,
): void {
  const latestSignal = useHomieStore((s) => {
    const list = s.extensions.recentSignals;
    return list.length > 0 ? list[list.length - 1] : null;
  });

  const onSignalRef = useRef(onSignal);
  onSignalRef.current = onSignal;

  const prefixesRef = useRef<readonly string[]>(
    Array.isArray(signalPrefixes) ? signalPrefixes : [signalPrefixes],
  );
  prefixesRef.current = Array.isArray(signalPrefixes) ? signalPrefixes : [signalPrefixes];

  const lastSeenIdRef = useRef<string | null>(latestSignal?.id ?? null);

  useEffect(() => {
    if (!latestSignal || latestSignal.id === lastSeenIdRef.current) {
      return;
    }
    lastSeenIdRef.current = latestSignal.id;
    const matched = prefixesRef.current.some(
      (prefix) => prefix.length > 0 && latestSignal.name.startsWith(prefix),
    );
    if (!matched) {
      return;
    }
    const timer = window.setTimeout(() => {
      onSignalRef.current();
    }, debounceMs);
    return () => window.clearTimeout(timer);
  }, [debounceMs, latestSignal]);
}
