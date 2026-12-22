// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { createContext, useCallback, useContext, useEffect, useRef, useState } from 'react';

export const ReportFailure = createContext<(error: unknown) => void>(() => {});

import { native } from './client';

// Serialize gestures such as confirmation and submit until the receipt arrives.
export function useCommand() {
  const report = useContext(ReportFailure);
  const running = useRef(false);
  const [busy, setBusy] = useState(false);
  const run = useCallback(
    async (work: () => Promise<unknown>) => {
      if (running.current) return;
      running.current = true;
      setBusy(true);
      try {
        await work();
      } catch (error) {
        report(error);
      } finally {
        running.current = false;
        setBusy(false);
      }
    },
    [report],
  );
  return { run, busy, report };
}

export function useCopyText(value: string) {
  const [copied, setCopied] = useState(false);
  const { run } = useCommand();
  useEffect(() => {
    if (!copied) return;
    const timeout = setTimeout(() => setCopied(false), 1400);
    return () => clearTimeout(timeout);
  }, [copied]);
  return {
    copied,
    copy: () =>
      run(async () => {
        await native.copyText(value);
        setCopied(true);
      }),
  };
}

// Read-only pages can refresh without reapplying an old result after navigation.
export function useResource<T>(read: () => Promise<T>) {
  type Result = { request: typeof read; sequence: number; value?: T; error?: unknown };
  const [result, setResult] = useState<Result>();
  const [sequence, setSequence] = useState(0);
  const refresh = useCallback(() => setSequence((i) => i + 1), []);
  useEffect(() => {
    let live = true;
    void read()
      .then((value) => {
        if (live) setResult({ request: read, sequence, value });
      })
      .catch((error) => {
        if (live) setResult({ request: read, sequence, error });
      });
    return () => {
      live = false;
    };
  }, [read, sequence]);
  const current = result?.request === read ? result : undefined;
  const loading = current?.sequence !== sequence;
  return { value: current?.value, loading, error: loading ? undefined : current?.error, refresh };
}
