// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { Photo } from '../../src/bridge/photo';
import { loadedPage, photoPages, requestOriginal } from '../../src/media/photoPages';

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
    pages = loadedPage(pages, old.gallery, extent);
    pages = photoPages(pictures, index, pages);
    const selected = pages.find((page) => page.index === index);
    assert.ok(selected?.viewer);
    assert.equal(selected.gallery, old.gallery);
    assert.deepEqual(selected.preview, extent);
    assert.equal(pages.length, 5);
    assert.equal(new Set(pages.map((page) => page.key)).size, 5);
    assert.ok(
      pages.every(
        (page) =>
          !page.viewer ||
          page.index === index ||
          (!!page.image && Math.abs(page.index - index) === 1),
      ),
    );
    pages = loadedPage(pages, selected.viewer, extent);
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
  assert.equal(loadedPage(returned, old, extent), returned);
  const replacement = photoPages(
    pictures.map((photo) => ({ ...photo, generation: '2' })),
    0,
    returned,
  );
  assert.equal(loadedPage(replacement, pages[0].gallery, extent), replacement);
  assert.equal(loadedPage(replacement, old, extent), replacement);
});

test('an original is explicit, cancellable on swipe, and never evicts the displayed preview', () => {
  const initial = photoPages(pictures, 0);
  const viewer = initial[0].viewer;
  assert.ok(viewer);
  const preview = loadedPage(initial, viewer, extent);
  const pages = requestOriginal(preview, 0, pictures[0]);
  const original = pages[0].original;
  assert.ok(original);
  const failed = loadedPage(pages, original, { width: 0, height: 0 });
  assert.equal(failed[0].viewer, viewer);
  assert.equal(failed[0].image, preview[0].image);
  const retry = requestOriginal(failed, 0, pictures[0]);
  assert.equal(loadedPage(retry, original, extent), retry);
  const moved = photoPages(pictures, 1, retry);
  assert.equal(moved[0].viewer, viewer);
  assert.ok(moved.every((page) => !page.original && !page.originalSize));
  assert.equal(loadedPage(moved, original, extent), moved);
});

test('a cache miss on a neighbor can only fetch a thumbnail after a deliberate selection', () => {
  const missing = { width: 0, height: 0 };
  const initial = photoPages(pictures, 0);
  const waiting = photoPages(pictures, 0, loadedPage(initial, initial[1].gallery, missing));
  assert.equal(waiting[1].gallery.purpose, 'gallery');
  const selected = photoPages(pictures, 1, waiting);
  const request = selected[1].gallery;
  assert.equal(request.purpose, 'selected');
  assert.equal(selected.filter((page) => page.gallery.purpose === 'selected').length, 1);
  assert.equal(
    loadedPage(selected, request, { ...extent, requestId: waiting[1].gallery.requestId }),
    selected,
  );
  const shown = loadedPage(selected, request, { ...extent, requestId: request.requestId });
  assert.deepEqual(shown[1].preview, extent);
  const moved = photoPages(pictures, 2, shown);
  assert.equal(moved[1].gallery.purpose, 'gallery');
  assert.deepEqual(moved[1].preview, extent);
  assert.equal(loadedPage(moved, request, missing), moved);
  assert.equal(photoPages(pictures, 2, moved), moved);
});

test('local photos and fully loaded viewers never start another network thumbnail request', () => {
  const missing = { width: 0, height: 0 };
  const local = pictures.map((p) => ({ ...p, kind: 'local' as const }));
  const localPages = photoPages(local, 0);
  const localMiss = loadedPage(localPages, localPages[0].gallery, missing);
  assert.equal(photoPages(local, 0, localMiss)[0].gallery.purpose, 'gallery');
  const initial = photoPages(pictures, 0);
  const viewer = initial[0].viewer;
  assert.ok(viewer);
  const ready = loadedPage(initial, viewer, extent);
  const miss = loadedPage(ready, ready[0].gallery, missing);
  assert.equal(photoPages(pictures, 0, miss)[0].gallery.purpose, 'gallery');
});
