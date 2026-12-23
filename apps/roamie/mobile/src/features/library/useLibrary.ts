// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useEffect, useRef, useState } from 'react';
import { request } from '../../bridge/client';
import type { AttachmentCategory, AttachmentPage, AttachmentPosition } from '../../bridge/types';

type Read = { after: AttachmentPosition | null };
type Results = { page: AttachmentPage; pending?: Read; failure?: Read };
const first = { after: null };

// A filter owns a mounted result set. Keep completed rows on screen while
// fetching the next page or retrying a refresh. Ignore retired session work.
export function useLibrary({
  generation,
  category,
  search,
  current = true,
  initial,
}: {
  generation: string;
  category: AttachmentCategory | null;
  search: string;
  current?: boolean;
  initial?: AttachmentPage;
}) {
  const [results, setResults] = useState<Results>(() =>
    initial
      ? { page: initial }
      : {
          page: { items: [], next: null },
          pending: first,
        },
  );
  const { page, pending, failure } = results;
  const refresh = useCallback(() => setResults(({ page }) => ({ page, pending: first })), []);
  const more = useCallback(
    () =>
      setResults((state) => {
        if (state.pending || state.failure || !state.page.next) return state;
        return { page: state.page, pending: { after: state.page.next } };
      }),
    [],
  );
  const retry = () => setResults((state) => ({ page: state.page, pending: state.failure }));
  useEffect(() => {
    if (!pending) return;
    let live = true;
    const { after } = pending;
    void request(generation, 'attachments', { query: { category, search, after } }).then(
      (result) => {
        if (!live) return;
        setResults((state) =>
          state.pending !== pending
            ? state
            : {
                page: after
                  ? {
                      items: state.page.items.concat(result.items),
                      next: result.next,
                    }
                  : result,
              },
        );
      },
      () => {
        if (live)
          setResults((state) =>
            state.pending !== pending ? state : { page: state.page, failure: pending },
          );
      },
    );
    return () => {
      live = false;
    };
  }, [generation, category, search, pending]);
  // A library opened while a new phone is catching up should not remain empty.
  const caughtUp = useRef(current);
  useEffect(() => {
    const justCaughtUp = current && !caughtUp.current;
    caughtUp.current = current;
    if (justCaughtUp && !page.items.length) refresh();
  }, [current, page.items.length, refresh]);
  return {
    items: page.items,
    next: page.next,
    loading: !!pending,
    failed: !!failure,
    refreshing: pending === first && page.items.length > 0,
    more,
    refresh,
    retry,
  };
}
