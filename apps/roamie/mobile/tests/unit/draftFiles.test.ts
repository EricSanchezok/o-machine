// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { LocalFile } from '../../src/bridge/types';
import { DraftFiles } from '../../src/features/chat/composer/draftFiles';

const photo: LocalFile = { id: 'one', photo: true, name: 'lake.png', bytes: 10, mime: 'image/png' };
const second = { ...photo, id: 'two' };

function editor() {
  const released: string[] = [];
  const changes: [string[], boolean][] = [];
  const files = new DraftFiles(
    (id) => released.push(id),
    ({ files, hasUnsentFiles }) => changes.push([files.map((file) => file.id), hasUnsentFiles]),
  );
  const leave = files.mount();
  files.add([photo]);
  return { files, leave, released, changes };
}

test('Back protects unsent selections and releases late picker results once', () => {
  const { files, leave, released, changes } = editor();
  assert.equal(files.hasUnsent, true);
  files.remove(photo);
  files.remove(photo);
  assert.equal(files.hasUnsent, false);
  leave();
  files.add([second]);
  assert.deepEqual(released, ['one', 'two']);
  assert.deepEqual(changes, [
    [['one'], true],
    [[], false],
  ]);
});

test('leaving during draft flush or upload retains private files until delivery settles', () => {
  for (const delivered of [true, false]) {
    const { files, leave, released, changes } = editor();
    assert.deepEqual(files.beginSend(), { files: ['one'], references: [] });
    assert.throws(() => files.beginSend());
    files.remove(photo);
    assert.equal(files.hasUnsent, false);
    leave();
    assert.deepEqual(released, []);
    files.finishSend(delivered);
    assert.deepEqual(released, ['one']);
    assert.deepEqual(changes, [
      [['one'], true],
      [['one'], false],
    ]);
  }
});

test('discarding a closed Bot draft releases unsent files exactly once and never takes an in-flight file', () => {
  const { files, leave, released, changes } = editor();
  files.add([second]);
  files.beginSend();
  files.discardUnsent();
  assert.deepEqual(released, []);
  files.finishSend(false);
  files.remove(photo);
  assert.equal(files.hasUnsent, true);
  files.discardUnsent();
  assert.equal(files.hasUnsent, false);
  assert.deepEqual(changes.at(-1), [[], false]);
  leave();
  assert.deepEqual(released, ['one', 'two']);
});

test('a failed upload keeps the selection but a reserved revision owns its files', () => {
  const { files, leave, released, changes } = editor();
  files.beginSend();
  files.finishSend(false);
  assert.equal(files.hasUnsent, true);
  assert.deepEqual(released, []);
  assert.deepEqual(files.beginSend(), { files: ['one'], references: [] });
  files.finishSend(true);
  assert.equal(files.hasUnsent, false);
  assert.deepEqual(changes, [
    [['one'], true],
    [['one'], false],
    [['one'], true],
    [['one'], false],
    [[], false],
  ]);
  files.add([second]);
  leave();
  assert.deepEqual(released, ['one', 'two']);
});

test('reuse preserves part order and never releases a remote blob as a local file', () => {
  const { files, leave, released } = editor();
  const position = { event_id: '18446744073709551615', part_index: 2 };
  const item = {
    position,
    created_at_ms: 0,
    blob: { blob_id: 'remote', mime: 'application/pdf', name: 'notes.pdf' },
  };
  assert.ok(files.attach(item, 'notes.pdf'));
  assert.ok(files.attach(item, 'notes.pdf'));
  files.add([second]);
  const other = { event_id: '17', part_index: 1 };
  assert.ok(
    files.attach(
      { ...item, position: other, blob: { ...item.blob, name: 'draft.pdf' } },
      'draft.pdf',
    ),
  );
  assert.deepEqual(files.beginSend(), {
    files: ['one', 'two'],
    references: [
      { draft_index: 1, position, blob_id: 'remote' },
      { draft_index: 3, position: other, blob_id: 'remote' },
    ],
  });
  assert.equal(files.attach(item, 'notes.pdf'), false);
  files.finishSend(false);
  leave();
  assert.deepEqual(released, ['one', 'two']);
});

test('a mixed draft enforces the native file count before handing off', () => {
  const { files, leave, released } = editor();
  const batch = Array.from({ length: 8 }, (_, index) => ({ ...photo, id: String(index) }));
  assert.equal(files.add(batch), false);
  assert.deepEqual(
    released,
    batch.map((file) => file.id),
  );
  assert.equal(files.add(batch.slice(0, 7)), true);
  assert.equal(
    files.attach(
      {
        position: { event_id: '1', part_index: 1 },
        created_at_ms: 0,
        blob: { blob_id: 'remote', mime: 'application/pdf', name: null },
      },
      'PDF',
    ),
    false,
  );
  leave();
});
