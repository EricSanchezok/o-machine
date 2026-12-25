// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { Photo } from '../../src/bridge/photo';
import {
  loadedPage,
  photoPages,
  requestOriginal,
  retryViewer,
  stripThumbnails,
} from '../../src/media/photoPages';

const pictures: Photo[] = Array.from({ length: 10 }, (_, i) => ({
  generation: '1',
  kind: 'blob',
  id: String(i % 3),
  mime: 'image/png',
  name: 'image.png',
}));
const extent = { width: 240, height: 160 };
test('changing pages keeps previews and completed neighbors while bounding full images', () => {
  let pages = photoPages(pictures, 0);
  for (let index = 0; index < pictures.length; index++) {
    const old = pages.find((page) => page.index === index);
    assert.ok(old);
    pages = loadedPage(pages, old.thumbnail, { ...extent, requestId: old.thumbnail.requestId });
    pages = photoPages(pictures, index, pages);
    const selected = pages.find((page) => page.index === index);
    assert.ok(selected?.viewer);
    assert.equal(selected.thumbnail, old.thumbnail);
    assert.deepEqual(selected.thumbnailSize, extent);
    assert.equal(pages.length, 5);
    assert.equal(new Set(pages.map((page) => page.key)).size, 5);
    assert.ok(
      pages.every(
        (page) =>
          !page.viewer ||
          page.index === index ||
          (!!page.viewerSize && Math.abs(page.index - index) === 1),
      ),
    );
    pages = loadedPage(pages, selected.viewer, { ...extent, requestId: selected.viewer.requestId });
    const next = photoPages(pictures, Math.max(0, index - 1), pages);
    assert.equal(next.find((page) => page.index === index)?.viewer, selected.viewer);
    assert.equal(photoPages(pictures, index, pages), pages);
  }
});
test('an interrupted viewer cannot replace a newer request or another session', () => {
  const pages = photoPages(pictures, 0);
  const old = pages[0].viewer;
  assert.ok(old);
  const returned = photoPages(pictures, 0, photoPages(pictures, 1, pages));
  assert.equal(loadedPage(returned, old, { ...extent, requestId: old.requestId }), returned);
  const replacement = photoPages(
    pictures.map((photo) => ({ ...photo, generation: '2' })),
    0,
    returned,
  );
  assert.equal(
    loadedPage(replacement, pages[0].thumbnail, {
      ...extent,
      requestId: pages[0].thumbnail.requestId,
    }),
    replacement,
  );
  assert.equal(loadedPage(replacement, old, { ...extent, requestId: old.requestId }), replacement);
});

test('an original is explicit, cancellable on swipe, and never evicts the displayed preview', () => {
  const initial = photoPages(pictures, 0);
  const viewer = initial[0].viewer;
  assert.ok(viewer);
  const preview = loadedPage(initial, viewer, { ...extent, requestId: viewer.requestId });
  const pages = requestOriginal(preview, viewer);
  const original = pages[0].original;
  assert.ok(original);
  const failed = loadedPage(pages, original, {
    width: 0,
    height: 0,
    requestId: original.requestId,
  });
  assert.equal(failed[0].viewer, viewer);
  assert.equal(failed[0].viewerSize, preview[0].viewerSize);
  const retry = requestOriginal(failed, viewer);
  assert.equal(loadedPage(retry, original, { ...extent, requestId: original.requestId }), retry);
  const moved = photoPages(pictures, 1, retry);
  assert.equal(moved[0].viewer, viewer);
  assert.ok(moved.every((page) => !page.original && !page.originalSize));
  assert.equal(loadedPage(moved, original, { ...extent, requestId: original.requestId }), moved);
});

test('a cache miss on a neighbor can only fetch a thumbnail after a deliberate selection', () => {
  const missing = { width: 0, height: 0 };
  const initial = photoPages(pictures, 0);
  const waiting = photoPages(
    pictures,
    0,
    loadedPage(initial, initial[1].thumbnail, {
      ...missing,
      requestId: initial[1].thumbnail.requestId,
    }),
  );
  assert.equal(waiting[1].thumbnail.thumbnailPolicy, 'cacheOnly');
  const selected = photoPages(pictures, 1, waiting);
  const request = selected[1].thumbnail;
  assert.equal(request.thumbnailPolicy, 'derived');
  assert.equal(selected.filter((page) => page.thumbnail.thumbnailPolicy === 'derived').length, 1);
  assert.equal(
    loadedPage(selected, request, { ...extent, requestId: waiting[1].thumbnail.requestId }),
    selected,
  );
  const shown = loadedPage(selected, request, { ...extent, requestId: request.requestId });
  assert.deepEqual(shown[1].thumbnailSize, extent);
  const moved = photoPages(pictures, 2, shown);
  assert.equal(moved[1].thumbnail.thumbnailPolicy, 'cacheOnly');
  assert.deepEqual(moved[1].thumbnailSize, extent);
  assert.equal(loadedPage(moved, request, { ...missing, requestId: request.requestId }), moved);
  assert.equal(photoPages(pictures, 2, moved), moved);
});

test('local photos and fully loaded viewers never start another network thumbnail request', () => {
  const missing = { width: 0, height: 0 };
  const local = pictures.map((p) => ({ ...p, kind: 'local' as const }));
  const localPages = photoPages(local, 0);
  const localMiss = loadedPage(localPages, localPages[0].thumbnail, {
    ...missing,
    requestId: localPages[0].thumbnail.requestId,
  });
  assert.equal(photoPages(local, 0, localMiss)[0].thumbnail.thumbnailPolicy, 'cacheOnly');
  const initial = photoPages(pictures, 0);
  const viewer = initial[0].viewer;
  assert.ok(viewer);
  const ready = loadedPage(initial, viewer, { ...extent, requestId: viewer.requestId });
  const miss = loadedPage(ready, ready[0].thumbnail, {
    ...missing,
    requestId: ready[0].thumbnail.requestId,
  });
  assert.equal(photoPages(pictures, 0, miss)[0].thumbnail.thumbnailPolicy, 'cacheOnly');
});

test('a thumbnail arriving during viewer retry cannot swallow a tap or overwrite a newer result', () => {
  const start = photoPages(pictures, 0);
  const viewer = start[0].viewer;
  assert.ok(viewer);
  const failed = loadedPage(start, viewer, { width: 0, height: 0, requestId: viewer.requestId });
  const afterThumbnail = loadedPage(failed, failed[0].thumbnail, {
    ...extent,
    requestId: failed[0].thumbnail.requestId,
  });
  assert.notEqual(afterThumbnail[0], failed[0]);
  const retried = retryViewer(afterThumbnail, viewer);
  const current = retried[0].viewer;
  assert.ok(current);
  assert.notEqual(current.requestId, viewer.requestId);
  assert.equal(retried[0].viewerSize, undefined);
  assert.deepEqual(retried[0].thumbnailSize, extent);
  assert.equal(retryViewer(retried, viewer), retried);
  assert.equal(loadedPage(retried, viewer, { ...extent, requestId: viewer.requestId }), retried);
  assert.equal(loadedPage(retried, current, { ...extent, requestId: viewer.requestId }), retried);
  const done = loadedPage(retried, current, { ...extent, requestId: current.requestId });
  assert.deepEqual(done[0].viewerSize, extent);
  assert.equal(retryViewer(done, current), done);
});

test('changing thumbnail eligibility never changes its fit or authorizes an adjacent original', () => {
  const start = photoPages(pictures, 0);
  const hit = loadedPage(start, start[0].thumbnail, {
    width: 0,
    height: 0,
    requestId: start[0].thumbnail.requestId,
  });
  const active = photoPages(pictures, 0, hit);
  assert.equal(active[0].thumbnail.thumbnailPolicy, 'derived');
  assert.equal(active[0].thumbnail.fit, 'contain');
  const moved = photoPages(pictures, 1, active);
  assert.equal(moved[0].thumbnail.fit, 'contain');
  assert.equal(moved[0].thumbnail.thumbnailPolicy, 'cacheOnly');
  assert.ok(active[0].viewer);
  assert.equal(requestOriginal(moved, active[0].viewer), moved);
});

test('a path change keeps the displayed blob but replaces requests and drops originals', () => {
  const session = { generation: '1', pairing: 'a' };
  let pages = photoPages(pictures, 0, [], session);
  const { thumbnail, viewer } = pages[0];
  assert.ok(viewer);
  pages = loadedPage(pages, thumbnail, { ...extent, requestId: thumbnail.requestId });
  pages = loadedPage(pages, viewer, { ...extent, requestId: viewer.requestId });
  pages = requestOriginal(pages, viewer);
  assert.ok(pages[0].original);
  const renewed = pictures.map((photo) => ({ ...photo, generation: '2' }));
  const resumed = photoPages(renewed, 0, pages, { generation: '2', pairing: 'a' });
  const current = resumed[0];
  assert.equal(current.key, pages[0].key);
  assert.equal(current.thumbnail.displayPairing, 'a');
  assert.deepEqual(current.thumbnailSize, extent);
  assert.equal(current.thumbnail.generation, '2');
  assert.notEqual(current.thumbnail.requestId, thumbnail.requestId);
  assert.equal(current.viewer?.displayPairing, 'a');
  assert.equal(current.viewer?.generation, '2');
  assert.notEqual(current.viewer?.requestId, viewer.requestId);
  assert.deepEqual(current.viewerSize, extent);
  assert.equal(current.original, undefined);
  const strip = stripThumbnails(resumed);
  assert.equal(strip[0].key, current.key);
  assert.equal(strip[0].source?.generation, '2');
  assert.equal(strip[0].source?.displayPairing, 'a');
  assert.equal(strip[0].source?.thumbnailPolicy, 'cacheOnly');
  assert.equal(strip[0].source?.fit, 'cover');
  assert.equal(strip[1].source, undefined);
  assert.equal(
    loadedPage(resumed, viewer, { requestId: viewer.requestId, width: 0, height: 0 }),
    resumed,
  );
  assert.equal(
    loadedPage(resumed, current.thumbnail, { requestId: thumbnail.requestId, width: 0, height: 0 }),
    resumed,
  );
  for (const other of [{ generation: '2', pairing: 'b' }, session, undefined]) {
    const replaced = photoPages(renewed, 0, resumed, other);
    assert.notEqual(replaced[0].key, current.key);
    assert.equal(replaced[0].thumbnailSize, undefined);
    assert.equal(replaced[0].viewerSize, undefined);
  }
});

test('reconnect retries an incomplete viewer and never keeps a local draft or warms a neighbor', () => {
  const before = { generation: '1', pairing: 'a' };
  const after = { generation: '2', pairing: 'a' };
  const photos = pictures.map((photo, i) =>
    i === 1 ? { ...photo, kind: 'local' as const } : photo,
  );
  const start = photoPages(photos, 0, [], before);
  const previous = start[0].viewer;
  assert.ok(previous);
  const failed = loadedPage(start, previous, {
    requestId: previous.requestId,
    width: 0,
    height: 0,
  });
  const renewed = photos.map((photo) => ({ ...photo, generation: '2' }));
  const pages = photoPages(renewed, 0, failed, after);
  assert.equal(pages[0].key, start[0].key);
  assert.notEqual(pages[0].viewer?.requestId, previous.requestId);
  assert.equal(pages[0].viewerSize, undefined);
  assert.equal(retryViewer(pages, previous), pages);
  assert.notEqual(pages[1].key, start[1].key);
  assert.equal(pages[1].thumbnail.displayPairing, undefined);
  assert.equal(pages.filter((page) => page.viewer).length, 1);
  assert.ok(pages.every((page) => page.thumbnail.thumbnailPolicy === 'cacheOnly'));
});
