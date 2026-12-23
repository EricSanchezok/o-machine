// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { Photo } from '../../src/bridge/photo';
import { loadedPage, photoPages } from '../../src/media/photoPages';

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
