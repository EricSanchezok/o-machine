// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useEffect, useRef, useState } from 'react';
import { botDirectoryRows, rosterMembershipChanged } from './botDirectory';
import { request } from './client';
import { useCommand, useResource } from './operations';
import type { ActiveHome, BotDirectoryPage } from './types';

export function useBotDirectory(home: ActiveHome, closed = false, search = '') {
  const { generation } = home.session;
  const roster = home.bots;
  const previousRoster = useRef(roster);
  const [additional, setAdditional] = useState<BotDirectoryPage & { first: BotDirectoryPage }>();
  const { busy: loadingMore, run } = useCommand();
  const {
    value: first,
    refresh,
    loading,
    error,
  } = useResource(
    useCallback(
      () => request(generation, 'bots', { closed, cursor: null, search: search || null }),
      [generation, closed, search],
    ),
  );
  const pages = additional?.first === first ? additional : undefined;
  const cursor = pages ? pages.cursor : first?.cursor;
  const bots = botDirectoryRows([...(first?.items ?? []), ...(pages?.items ?? [])], roster);

  useEffect(() => {
    const previous = previousRoster.current;
    previousRoster.current = roster;
    // Preserve the reader's position beyond the first page until explicit refresh.
    if (!pages && !loadingMore && rosterMembershipChanged(previous, roster)) refresh();
  }, [roster, refresh, pages, loadingMore]);

  function loadMore() {
    if (!first || !cursor || loading) return;
    return run(async () => {
      const page = await request(generation, 'bots', { closed, cursor, search: search || null });
      setAdditional({
        first,
        items: [...(pages?.items ?? []), ...page.items],
        cursor: page.cursor,
      });
    });
  }
  return { bots, hasMore: !!cursor, loadMore, loadingMore, refresh, loading, error };
}
