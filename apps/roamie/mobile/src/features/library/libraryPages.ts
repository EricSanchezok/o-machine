// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AttachmentPage, AttachmentQuery } from '../../bridge/types';
import { isPhoto } from './library';

export type LibraryFilter = Pick<AttachmentQuery, 'category' | 'search'>;
type Read = { query: AttachmentQuery; albumOnly: boolean };
type Pages = {
  filter: LibraryFilter;
  grid: AttachmentPage;
  // Only a mixed grid needs an additional photo-only continuation. Its
  // cursor must never be used to continue the documents in the grid.
  photoContinuation?: AttachmentPage;
  pending?: Read;
  failure?: Read;
};
type Change =
  | { type: 'refresh'; filter: LibraryFilter }
  | { type: 'next'; album: boolean }
  | { type: 'retry' }
  | { type: 'failed'; read: Read }
  | { type: 'received'; read: Read; page: AttachmentPage };

export function startLibrary(filter: LibraryFilter): Pages {
  return {
    filter,
    grid: { items: [], next: null },
    pending: { query: { ...filter, after: null }, albumOnly: false },
  };
}

export function albumPage(
  grid: AttachmentPage,
  photoContinuation?: AttachmentPage,
): AttachmentPage {
  const photos = grid.items.filter(isPhoto);
  return photoContinuation
    ? { items: photos.concat(photoContinuation.items), next: photoContinuation.next }
    : { items: photos, next: grid.next };
}

export function reduceLibrary(state: Pages, change: Change): Pages {
  switch (change.type) {
    case 'refresh':
      return {
        ...state,
        pending: { query: { ...change.filter, after: null }, albumOnly: false },
        failure: undefined,
      };
    case 'next': {
      if (state.pending) return state;
      const albumOnly = change.album && state.filter.category === null;
      // A failed grid refresh must not replace an open photo on retry.
      // A mixed grid and its photo continuation have different cursors.
      if (state.failure?.albumOnly === albumOnly && (!change.album || state.failure.query.after))
        return state;
      const after =
        albumOnly && state.photoContinuation ? state.photoContinuation.next : state.grid.next;
      if (!after) return state;
      const { search, category } = state.filter;
      return {
        ...state,
        failure: undefined,
        pending: {
          albumOnly,
          query: { search, category: albumOnly ? 'photo' : category, after },
        },
      };
    }
    case 'retry':
      if (!state.failure || state.pending) return state;
      return { ...state, pending: { ...state.failure }, failure: undefined };
    case 'failed': {
      if (state.pending !== change.read) return state;
      // Never make rows from the previous filter actionable after a failed search.
      const { category, search } = change.read.query;
      if (
        !change.read.albumOnly &&
        (state.filter.category !== category || state.filter.search !== search)
      ) {
        return {
          filter: { category, search },
          grid: { items: [], next: null },
          failure: change.read,
        };
      }
      return { ...state, pending: undefined, failure: change.read };
    }
    case 'received': {
      if (state.pending !== change.read) return state;
      const { category, search, after } = change.read.query;
      const { items, next } = change.page;
      if (!after) return { filter: { category, search }, grid: change.page };
      if (change.read.albumOnly) {
        const previous = state.photoContinuation?.items ?? [];
        return {
          ...state,
          pending: undefined,
          photoContinuation: { items: previous.concat(items), next },
        };
      }
      // The next mixed page may overlap the former photo continuation.
      return { filter: state.filter, grid: { items: state.grid.items.concat(items), next } };
    }
  }
}
