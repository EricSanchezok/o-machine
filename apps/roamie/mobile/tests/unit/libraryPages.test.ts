// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { AttachmentPosition } from '../../src/bridge/types';
import { albumPage, reduceLibrary, startLibrary } from '../../src/features/library/libraryPages';

function occurrence(id: number, mime = 'image/png') {
  return {
    position: { event_id: String(id), part_index: 0 },
    created_at_ms: 0,
    blob: { blob_id: 'repeated', name: null, mime },
  };
}
type Pages = ReturnType<typeof startLibrary>;
function receive(
  state: Pages,
  items: ReturnType<typeof occurrence>[],
  next: AttachmentPosition | null = null,
) {
  assert.ok(state.pending);
  return reduceLibrary(state, { type: 'received', read: state.pending, page: { items, next } });
}
function fail(state: Pages) {
  assert.ok(state.pending);
  return reduceLibrary(state, { type: 'failed', read: state.pending });
}
const photos = { category: 'photo', search: 'Study' } as const;
const album = { type: 'next', album: true } as const;
const grid = { type: 'next', album: false } as const;
const retry = { type: 'retry' } as const;
test('a failed album continuation retries the same cursor once and updates the photo grid', () => {
  const first = Array.from({ length: 36 }, (_, index) => occurrence(42 - index));
  const cursor = first[35].position;
  const ready = receive(startLibrary(photos), first, cursor);
  const requested = reduceLibrary(ready, album);
  assert.ok(requested.pending);
  const failed = fail(requested);
  assert.equal(reduceLibrary(failed, album), failed);
  assert.equal(reduceLibrary(failed, grid), failed);
  const replay = reduceLibrary(failed, retry);
  assert.deepEqual(replay.pending?.query, { ...photos, after: cursor });
  assert.equal(reduceLibrary(replay, retry), replay);
  assert.equal(reduceLibrary(replay, album), replay);
  assert.equal(reduceLibrary(replay, { type: 'failed', read: requested.pending }), replay);
  const last = receive(
    replay,
    Array.from({ length: 6 }, (_, index) => occurrence(6 - index)),
  );
  assert.equal(last.grid.items.length, 42);
  assert.equal(last.grid.items[35], first[35]);
  assert.equal(last.grid.items[41].position.event_id, '1');
  assert.equal(reduceLibrary(last, album), last);
});
test('photo-only reads never advance a mixed grid past a document or duplicate an occurrence', () => {
  const a = occurrence(4);
  const b = occurrence(3, 'application/pdf');
  const c = occurrence(2, 'text/plain');
  const d = occurrence(1);
  const ready = receive(startLibrary({ category: null, search: 'trip' }), [a, b], b.position);
  const failed = fail(reduceLibrary(ready, album));
  const replay = reduceLibrary(failed, retry);
  assert.deepEqual(replay.pending?.query, { category: 'photo', search: 'trip', after: b.position });
  const complete = receive(replay, [d]);
  assert.deepEqual(albumPage(complete.grid, complete.photoContinuation), {
    items: [a, d],
    next: null,
  });
  assert.equal(reduceLibrary(complete, album), complete);
  for (const state of [failed, complete]) {
    const next = reduceLibrary(state, grid);
    assert.deepEqual(next.pending?.query, { search: 'trip', category: null, after: b.position });
    const final = receive(next, [c, d]);
    assert.deepEqual(final.grid.items, [a, b, c, d]);
    assert.deepEqual(albumPage(final.grid, final.photoContinuation), { items: [a, d], next: null });
  }
});
test('a filter change retains measurements and rows until settled, ignoring late pages', () => {
  const item = occurrence(2);
  const ready = receive(startLibrary(photos), [item], item.position);
  const old = reduceLibrary(ready, album);
  const filter = { category: null, search: 'files' };
  assert.ok(old.pending);
  const replacing = reduceLibrary(old, { type: 'refresh', filter });
  assert.equal(replacing.grid, ready.grid);
  assert.equal(
    reduceLibrary(replacing, {
      type: 'received',
      read: old.pending,
      page: { items: [occurrence(1)], next: null },
    }),
    replacing,
  );
  const failed = fail(replacing);
  assert.deepEqual(failed.grid.items, []);
  assert.deepEqual(failed.filter, filter);
  const replay = reduceLibrary(failed, retry);
  assert.deepEqual(replay.pending?.query, { ...filter, after: null });
  assert.equal(receive(replay, []).failure, undefined);
});
test('failed refreshes do not replace selected occurrences when continuing an album', () => {
  const item = occurrence(2);
  const ready = receive(startLibrary(photos), [item], item.position);
  const failed = fail(reduceLibrary(ready, { type: 'refresh', filter: photos }));
  const next = reduceLibrary(failed, album);
  assert.deepEqual(next.pending?.query, { ...photos, after: item.position });
  assert.equal(receive(next, [occurrence(1)]).grid.items[0], item);
});
