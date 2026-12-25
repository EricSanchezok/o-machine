// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { PhotoIdentity } from '../../src/bridge/photo';
import { translator } from '../../src/i18n/locale';
import {
  bindPreview,
  blobPhoto,
  cachedThumbnail,
  loadedPreview,
  schedulePhotoDownload,
} from '../../src/media/photoPreview';

const photo: PhotoIdentity = { generation: 'one', kind: 'blob', id: 'picture' };
test('photo display names are local to the reader and do not enter thumbnail requests', () => {
  const blob = { name: 'folder/pic.HEIC', mime: 'image/heic', blob_id: photo.id };
  const input = blobPhoto(photo.generation, blob, translator('zh-Hans'));
  assert.deepEqual(input, { ...photo, name: 'pic.HEIC', mime: blob.mime });
  assert.equal(blob.name, 'folder/pic.HEIC');
  assert.equal(blobPhoto('two', { ...blob, name: null }, translator('zh-Hans')).name, '图片');
  assert.deepEqual(cachedThumbnail(input), {
    ...photo,
    requestId: '0',
    rendition: 'thumbnail',
    fit: 'cover',
    thumbnailPolicy: 'cacheOnly',
  });
});

const dimensions = { width: 600, height: 400 };
const missing = { width: 0, height: 0 };

test('streaming updates keep a visible photo eligible without extending its dwell time', (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let preview = bindPreview(photo, true);
  const cache = preview.source;
  schedulePhotoDownload(cache, (change) => {
    preview = change(preview);
  });
  for (let i = 0; i < 10; i++) {
    t.mock.timers.tick(19);
    preview = bindPreview({ ...photo }, true, preview);
    assert.equal(preview.source, cache);
  }
  t.mock.timers.tick(10);
  assert.equal(preview.source.thumbnailPolicy, 'allowOriginal');
  assert.equal(loadedPreview(preview, { ...missing, requestId: cache.requestId }), preview);
  assert.equal(preview.ratio, undefined);
});

test('leaving early cancels the timer and a cache hit wins a race with a scheduled read', (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let preview = bindPreview(photo, true);
  const cache = preview.source;
  const cancel = schedulePhotoDownload(cache, () => assert.fail('offscreen download'));
  t.mock.timers.tick(199);
  cancel();
  t.mock.timers.tick(1);
  schedulePhotoDownload(cache, (change) => {
    preview = change(preview);
  });
  preview = loadedPreview(preview, { ...dimensions, requestId: cache.requestId });
  t.mock.timers.tick(200);
  assert.equal(preview.source, cache);
  assert.equal(preview.ratio, 1.5);
});

test('revoking network access keeps a rendered preview without reauthorizing download on return', (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let preview = bindPreview(photo, true);
  schedulePhotoDownload(preview.source, (change) => {
    preview = change(preview);
  });
  t.mock.timers.tick(200);
  const requestId = preview.source.requestId;
  preview = loadedPreview(preview, { ...dimensions, requestId });
  const cached = bindPreview(photo, false, preview);
  assert.equal(cached.ratio, 1.5);
  assert.equal(cached.source.thumbnailPolicy, 'cacheOnly');
  assert.equal(loadedPreview(cached, { ...missing, requestId }), cached);
  assert.equal(bindPreview(photo, true, cached), cached);
  for (const replacement of [{ generation: 'two' }, { kind: 'local' as const }, { id: 'other' }]) {
    const next = bindPreview({ ...photo, ...replacement }, false, cached);
    assert.equal(next.ratio, undefined);
    assert.equal(loadedPreview(next, { ...dimensions, requestId: cached.source.requestId }), next);
  }
});

test('revisiting a failed photo ignores results from an earlier automatic request', (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let preview = bindPreview(photo, true);
  const settle = () => {
    schedulePhotoDownload(preview.source, (change) => {
      preview = change(preview);
    });
    t.mock.timers.tick(200);
    return preview.source.requestId;
  };
  const first = settle();
  preview = loadedPreview(preview, { ...missing, requestId: first });
  assert.equal(preview.ratio, 0);
  preview = bindPreview(photo, false, preview);
  const second = settle();
  assert.notEqual(first, second);
  assert.equal(loadedPreview(preview, { ...missing, requestId: first }), preview);
  assert.equal(loadedPreview(preview, { ...dimensions, requestId: second }).ratio, 1.5);
});
