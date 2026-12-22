// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { Message, Part } from '../../src/bridge/types';
import { messageText, quoteLookup } from '../../src/features/chat/timeline/messageText';

import { translator } from '../../src/i18n/locale';

const t = translator('en');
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
  const main = quoteLookup([source, nearby], t);
  const empty = quoteLookup([], t);
  const other = quoteLookup([row(source.event_id, { kind: 'text', text: 'Forest' })], t);
  assert.equal(main(null), undefined);
  assert.equal(main(nearby.event_id)?.text, 'Harbor');
  assert.equal(main(source.event_id)?.text, 'Garden');
  assert.equal(empty(source.event_id)?.text, t('missingQuote'));
  assert.equal(other(nearby.event_id)?.text, t('missingQuote'));
  assert.equal(other(source.event_id)?.text, 'Forest');
});

test('quote previews fit the text limit without cutting a surrogate pair or changing copied text', () => {
  const message = row('1', { kind: 'text', text: `${'a'.repeat(159)}🌷` });
  const quote = quoteLookup([message], t);
  assert.equal(quote('1')?.text, 'a'.repeat(159));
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
    t,
  );
  assert.equal(quote('1')?.text, t('missingQuote'));
  assert.equal(quote('2')?.text, 'A note\ngarden.txt');
});

test('a quoted list keeps its numbering and words without changing the original or a user message', () => {
  const text = '1. **柳树** — 看倒影\n\n2. [石桥](https://example.org/bridge) — *低角度*';
  const reply = row('1', { kind: 'text', text });
  reply.role = 'assistant';
  const quote = quoteLookup([reply, row('2', { kind: 'text', text })], t);
  assert.equal(quote('1')?.text, '1. 柳树 — 看倒影 2. 石桥 — 低角度');
  assert.equal(quote('2')?.text, text);
  assert.equal(messageText(reply.parts), text);
});

test('an assistant quote keeps code and filenames literal and never loads an image', () => {
  const reply = row(
    '3',
    { kind: 'text', text: '### Field notes\n`**star**` ![willow](https://example.org/tree.jpg)' },
    { kind: 'blob', blob: { blob_id: 'private', mime: 'text/plain', name: '__lake__.txt' } },
  );
  reply.role = 'assistant';
  const quote = quoteLookup([reply], t);
  assert.equal(quote('3')?.text, 'Field notes **star** willow\n__lake__.txt');
});

test('a photo quote represents the whole event and counts attachments without exposing private names', () => {
  const photo = (id: string): Part => ({
    kind: 'blob',
    blob: { blob_id: id, name: 'internal.png', mime: 'image/png' },
  });
  const images = row('1', { kind: 'text', text: 'April' }, photo('id-1'), photo('id-2'));
  const english = quoteLookup([images], translator('en'));
  const chinese = quoteLookup([images], translator('zh-Hans'));
  assert.deepEqual(english('1'), { text: '2 images · April', photoId: 'id-1' });
  assert.deepEqual(chinese('1'), { text: '2 张图片 · April', photoId: 'id-1' });
  assert.deepEqual(chinese('2'), { text: translator('zh-Hans')('missingQuote') });
  assert.equal(english(null), undefined);
  assert.deepEqual(quoteLookup([row('3', photo('id-3'))], t)('3'), {
    text: 'Image',
    photoId: 'id-3',
  });
});
