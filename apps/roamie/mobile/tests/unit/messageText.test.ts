// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { Message, Part } from '../../src/bridge/types';
import { messageText, quoteLookup } from '../../src/features/chat/messageText';

function row(event_id: string, ...parts: Part[]): Message {
  return {
    event_id,
    parts,
    role: 'user',
    reply_to: null,
    local_message_id: null,
    created_at_ms: 100,
    interrupted: false,
  };
}

test('each channel only resolves its own exact message IDs', () => {
  const source = row('9007199254740993', { kind: 'text', text: 'Garden' });
  const nearby = row('9007199254740992', { kind: 'text', text: 'Harbor' });
  const main = quoteLookup([source, nearby], 'Unavailable');
  const empty = quoteLookup([], 'Unavailable');
  const other = quoteLookup(
    [row(source.event_id, { kind: 'text', text: 'Forest' })],
    'Unavailable',
  );
  assert.equal(main(null), undefined);
  assert.equal(main(nearby.event_id), 'Harbor');
  assert.equal(main(source.event_id), 'Garden');
  assert.equal(empty(source.event_id), 'Unavailable');
  assert.equal(other(nearby.event_id), 'Unavailable');
  assert.equal(other(source.event_id), 'Forest');
});

test('quote previews fit the text limit without cutting a surrogate pair or changing copied text', () => {
  const message = row('1', { kind: 'text', text: `${'a'.repeat(159)}🌷` });
  const quote = quoteLookup([message], 'Unavailable');
  assert.equal(quote('1'), 'a'.repeat(159));
  assert.equal(messageText(message.parts), `${'a'.repeat(159)}🌷`);
});

test('file references use display names and unsupported parts reveal no identifiers', () => {
  const quote = quoteLookup(
    [
      row('1', { kind: 'unsupported' }),
      row(
        '2',
        { kind: 'text', text: 'A note' },
        { kind: 'blob', blob: { blob_id: 'private', mime: 'text/plain', name: 'garden.txt' } },
      ),
    ],
    'Missing',
  );
  assert.equal(quote('1'), 'Missing');
  assert.equal(quote('2'), 'A note\ngarden.txt');
});

test('a quoted list keeps its numbering and words without changing the original or a user message', () => {
  const text = '1. **柳树** — 看倒影\n\n2. [石桥](https://example.org/bridge) — *低角度*';
  const reply = row('1', { kind: 'text', text });
  reply.role = 'assistant';
  const quote = quoteLookup([reply, row('2', { kind: 'text', text })], 'Unavailable');
  assert.equal(quote('1'), '1. 柳树 — 看倒影 2. 石桥 — 低角度');
  assert.equal(quote('2'), text);
  assert.equal(messageText(reply.parts), text);
});

test('an assistant quote keeps code and filenames literal and never loads an image', () => {
  const reply = row(
    '3',
    { kind: 'text', text: '### Field notes\n`**star**` ![willow](https://example.org/tree.jpg)' },
    { kind: 'blob', blob: { blob_id: 'private', mime: 'text/plain', name: '__lake__.txt' } },
  );
  reply.role = 'assistant';
  const quote = quoteLookup([reply], 'Missing');
  assert.equal(quote('3'), 'Field notes **star** willow\n__lake__.txt');
});
