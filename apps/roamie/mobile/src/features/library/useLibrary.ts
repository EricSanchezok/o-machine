// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useEffect, useLayoutEffect, useMemo, useReducer, useRef } from 'react';
import { request } from '../../bridge/client';
import { albumPage, type LibraryFilter, reduceLibrary, startLibrary } from './libraryPages';

export function useLibrary({
  generation,
  category,
  search,
  current,
}: LibraryFilter & { generation: string; current: boolean }) {
  const filter = useMemo(() => ({ category, search }), [category, search]);
  const [pages, dispatch] = useReducer(reduceLibrary, filter, startLibrary);
  const { grid, photoContinuation, pending, failure } = pages;
  const refresh = useCallback(() => dispatch({ type: 'refresh', filter }), [filter]);
  const more = useCallback(() => dispatch({ type: 'next', album: false }), []);
  const moreInAlbum = useCallback(() => dispatch({ type: 'next', album: true }), []);
  const retry = useCallback(() => dispatch({ type: 'retry' }), []);

  // Keep the measured list mounted while a replacement filter is pending.
  const previous = useRef(filter);
  useLayoutEffect(() => {
    if (previous.current === filter) return;
    previous.current = filter;
    refresh();
  }, [filter, refresh]);

  useEffect(() => {
    if (!pending) return;
    let live = true;
    void request(generation, 'attachments', { query: pending.query }).then(
      (page) => {
        if (live) dispatch({ type: 'received', read: pending, page });
      },
      () => {
        if (live) dispatch({ type: 'failed', read: pending });
      },
    );
    return () => {
      live = false;
    };
  }, [generation, pending]);

  // The first sync may complete while the first local query is still pending.
  const caughtUp = useRef(current);
  useEffect(() => {
    if (current && !caughtUp.current && !grid.items.length) refresh();
    caughtUp.current = current;
  }, [current, grid.items.length, refresh]);

  const photos = useMemo(() => albumPage(grid, photoContinuation), [grid, photoContinuation]);
  return {
    filter: pages.filter,
    items: grid.items,
    replacing: pages.filter.category !== category || pages.filter.search !== search,
    loading: !!pending && !pending.albumOnly,
    failed: !!failure && !failure.albumOnly,
    refreshing: pending?.query.after === null && !!grid.items.length,
    more,
    refresh,
    retry,
    album: {
      ...photos,
      more: moreInAlbum,
      loading: !!pending,
      failed: !!failure?.query.after && failure.albumOnly === (pages.filter.category === null),
      retry,
    },
  };
}
