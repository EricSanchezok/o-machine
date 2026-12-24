// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { Part } from '../../src/bridge/types';
import { markdownLayout, parseMarkdown } from '../../src/design/markdown/content';
import { messageParts, visibleAnswer } from '../../src/features/chat/timeline/messageParts';

const image: Part = { kind: 'blob', blob: { blob_id: '10', mime: 'image/png', name: null } };
const caption: Part = { kind: 'text', text: 'Lake' };
const document: Part = {
  kind: 'blob',
  blob: { blob_id: '12', mime: 'text/plain', name: 'notes.txt' },
};

test('only an answer in the visible rows moves navigation away from the reading surface', () => {
  const visible = new Set(['now']);
  const drawing: Part = { kind: 'presentation', document_id: 'diagram' };
  assert.equal(visibleAnswer(visible, 'now', [caption, drawing]), true);
  assert.equal(visibleAnswer(visible, 'past', [drawing]), false);
  assert.equal(visibleAnswer(visible, 'now', [caption, image]), false);
});

test('a caption follows its images without changing the event or reordering assistant blocks', () => {
  const parts = [caption, image, document, image];
  const sent = messageParts(parts, true, false);
  assert.deepEqual(
    sent.visible.map((row) => row.part),
    [image, document, image, caption],
  );
  assert.deepEqual(
    sent.visible.map((row) => row.photo?.index),
    [0, undefined, 1, undefined],
  );
  assert.equal(new Set(sent.visible.map((row) => row.key)).size, 4);
  const received = messageParts(parts, false, false);
  assert.deepEqual(
    received.visible.map((row) => row.part),
    [caption, image, document, image],
  );
  assert.equal(sent.visible[3].key, received.visible[0].key);
  assert.equal(parts[0], caption);
});

test('expanding a large message preserves each prior selection and exposes only visible images', () => {
  const parts = [caption, ...Array<Part>(15).fill(image)];
  const before = messageParts(parts, true, false);
  const after = messageParts(parts, true, true);
  assert.equal(before.photos.length, 12);
  assert.equal(after.photos.length, 15);
  assert.deepEqual(after.visible.slice(0, 12), before.visible);
});

test('only parsed code and tables reserve a horizontal pan', () => {
  const layout = (text: string) => markdownLayout(parseMarkdown(text));
  assert.equal(layout('First | second\nOne line'), 'compact');
  assert.equal(layout('One \u0060short code\u0060 sample.'), 'compact');
  assert.equal(layout('1. Hello\n2. World'), 'column');
  assert.equal(layout('> A quote'), 'column');
  assert.equal(layout('A|B\n---|---\n1|2'), 'scrollable');
  assert.equal(layout('~~~\nlet i = 0;\n~~~'), 'scrollable');
  assert.equal(layout('    indented block'), 'scrollable');
  assert.equal(markdownLayout(null), 'compact');
});

test('a relayed answer follows the readable caption and stays out of the photo gallery', () => {
  const answer: Part = { kind: 'presentation', document_id: 'card' };
  const parts = [caption, answer, image];
  const { visible, photos } = messageParts(parts, true, false);
  assert.deepEqual(
    visible.map(({ part }) => part),
    [image, caption, answer],
  );
  assert.equal(visible.at(-1)?.key, 'presentation/1');
  assert.equal(photos.length, 1);
});
