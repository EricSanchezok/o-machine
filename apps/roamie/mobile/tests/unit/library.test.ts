// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { LibraryItem } from '../../src/bridge/types';
import { columnsFor, entryKey, isPhoto } from '../../src/features/library/library';

import { translator } from '../../src/i18n/locale';
import { fileDisplayName, fileKind } from '../../src/media/fileType';

const item: LibraryItem = {
  position: { event_id: '18446744073709551615', part_index: 0 },
  created_at_ms: 0,
  blob: {
    name: 'folder/夏日记录.docx',
    mime: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
    blob_id: 'same',
  },
};
test('document labels, identity and grouping do not depend on a unique filename or blob', () => {
  const t = translator('en');
  assert.equal(fileDisplayName(item.blob, t), '夏日记录.docx');
  assert.equal(fileKind(item.blob.mime), 'document');
  assert.equal(
    fileDisplayName({ ...item.blob, name: 'folder\\Notes.html ', mime: 'text/plain' }, t),
    'Notes.html',
  );
  assert.equal(fileDisplayName({ ...item.blob, name: 'folder/  ' }, t), 'Document');
  assert.equal(
    fileDisplayName({ ...item.blob, name: null, mime: 'application/pdf' }, t),
    'PDF document',
  );
  assert.equal(isPhoto(item), false);
  assert.notEqual(
    entryKey(item),
    entryKey({ ...item, position: { ...item.position, part_index: 1 } }),
  );
  assert.equal(isPhoto({ ...item, blob: { ...item.blob, mime: 'IMAGE/PNG; x=y' } }), true);
});
test('a narrow window or large type leaves room to read a name', () => {
  assert.equal(columnsFor(null, 400, 1), 2);
  assert.equal(columnsFor(null, 400, 1.6), 1);
  assert.equal(columnsFor('photo', 400, 1.6), 3);
  assert.equal(columnsFor('photo', 240, 1), 2);
  for (const filter of ['document', 'other'] as const) assert.equal(columnsFor(filter, 640, 1), 1);
});
