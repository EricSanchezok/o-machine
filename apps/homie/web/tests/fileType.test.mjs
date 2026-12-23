// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { resolveFileType } from '../src/design/fileType.ts';

test('a name cannot override a recognized media type or enable the wrong reader', () => {
  assert.deepEqual(resolveFileType(' Text/Plain; Charset=utf-8', 'notes.html'), {
    kind: 'text',
    format: null,
    readable: true,
  });
  assert.deepEqual(resolveFileType('application/pdf', 'notes.md'), {
    kind: 'pdf',
    format: 'pdf',
    readable: false,
  });
  assert.equal(resolveFileType('text/javascript', 'script.json').format, 'js');
  assert.equal(resolveFileType('application/vnd.ms-excel', 'sheet.doc').format, 'xls');
  assert.equal(resolveFileType('text/csv', 'notes.tsv').format, 'csv');
  assert.equal(resolveFileType('text/tab-separated-values', 'data.csv').format, 'tsv');
  assert.equal(resolveFileType('application/json', 'config').format, 'json');
  assert.equal(resolveFileType('application/octet-stream', 'notes.MD').kind, 'markdown');
  assert.equal(
    resolveFileType(
      'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
      'paper.docx',
    ).format,
    'docx',
  );
});

test('image membership is independent of the supported thumbnail and compression formats', () => {
  for (const mime of [' IMAGE/PNG ; Charset=UTF-8', 'image/svg+xml', 'image/heic', 'IMAGE/GIF']) {
    assert.equal(resolveFileType(mime).kind, 'image');
    assert.equal(resolveFileType(mime, 'image.pdf').kind, 'image');
  }
  for (const mime of ['image', 'image/', 'image/*;q=0.8', 'text/plain;name=image.png']) {
    assert.notEqual(resolveFileType(mime).kind, 'image');
  }
});
