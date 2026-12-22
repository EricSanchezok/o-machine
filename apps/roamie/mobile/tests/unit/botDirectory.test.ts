// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  botDirectoryRows,
  botDisplayNames,
  rosterMembershipChanged,
} from '../../src/bridge/botDirectory';
import type { Bot } from '../../src/bridge/types';

const atlas: Bot = {
  bot_id: 'atlas',
  updated_at_ms: 1,
  status: 'running',
  status_note: null,
  name: 'Atlas',
};
const river: Bot = { ...atlas, bot_id: 'river', name: 'River' };
const idle: Bot = { ...atlas, updated_at_ms: 3, status: 'idle', status_note: 'Finished' };

test('unique names stay readable and duplicate names remain distinguishable', () => {
  const labels = botDisplayNames([atlas, river, { ...atlas, bot_id: 'second' }]);
  assert.equal(labels.get('river'), 'River');
  assert.equal(labels.get('atlas'), 'Atlas · atlas');
  assert.equal(labels.get('second'), 'Atlas · second');
  assert.equal(labels.get('absent'), undefined);
  assert.equal(botDisplayNames([atlas]).get('atlas'), 'Atlas');
});

test('the main conversation cannot be confused with a Bot of the same name', () => {
  const names = botDisplayNames([river, { ...atlas, name: '主对话' }], { reservedName: '主对话' });
  assert.equal(names.get('river'), 'River');
  assert.equal(names.get('atlas'), '主对话 · atlas');
});

test('short labels for referenced Bots preserve both identity and any known name', () => {
  const names = botDisplayNames([atlas], {
    references: { ids: ['atlas', 'bot_1797827014462_20261221'], label: 'Bot' },
  });
  assert.deepEqual(
    [...names],
    [
      ['atlas', 'Atlas'],
      ['bot_1797827014462_20261221', 'Bot · 261221'],
    ],
  );
});

test('short labels never merge same-name Bots with a matching suffix', () => {
  const ids = ['first-123456', 'second-123456', 'newer-654321'];
  const names = botDisplayNames(ids.map((bot_id) => ({ ...atlas, bot_id })));
  assert.equal(names.get(ids[2]), 'Atlas · 654321');
  assert.equal(new Set(names.values()).size, 3);
  assert.equal(names.size, 3);
  const followed = botDisplayNames([], { references: { ids, label: 'Bot' } });
  assert.equal(new Set(followed.values()).size, 3);
});

test('a generated Bot label cannot impersonate a literal name', () => {
  const bots = [
    { ...atlas, bot_id: 'bot_000123456' },
    { ...atlas, bot_id: 'bot_000654321' },
    { ...river, name: 'Atlas · 123456' },
  ];
  const labels = botDisplayNames(bots);
  assert.equal(labels.get('river'), 'Atlas · 123456');
  assert.equal(new Set(labels.values()).size, 3);
});

test('a short ID used as a name stays readable and a suffix keeps complete code points', () => {
  const sameId = { ...atlas, name: 'atlas' };
  const name = 'Floating';
  const labels = botDisplayNames([
    sameId,
    { ...river, name },
    { ...atlas, bot_id: 'bot_🌙abcde', name },
  ]);
  assert.equal(labels.get('atlas'), 'atlas');
  assert.equal(labels.get('bot_🌙abcde'), 'Floating · 🌙abcde');
});

test('apply newer roster activity in place without changing page membership', () => {
  const distant = { ...river, bot_id: 'distant' };
  assert.deepEqual(botDirectoryRows([river, atlas], [idle, distant]), [river, idle]);
  assert.deepEqual(botDirectoryRows([idle], [atlas]), [idle]);
  assert.deepEqual(botDirectoryRows([], [river]), []);
  const closed: Bot = { ...atlas, status: 'closed' };
  assert.deepEqual(botDirectoryRows([closed], [idle]), [closed]);
});

test('overlapping directory pages keep one entry per Bot and the newest observation', () => {
  const renamed = { ...river, name: 'Delta', updated_at_ms: 4 };
  assert.deepEqual(botDirectoryRows([idle, river, atlas, renamed], [atlas]), [idle, renamed]);
  assert.deepEqual(botDirectoryRows([atlas, river], [renamed, idle]), [idle, renamed]);
});

test('reordering and status updates do not invalidate the directory', () => {
  assert.equal(rosterMembershipChanged([river, atlas], [idle, river]), false);
  assert.equal(rosterMembershipChanged([atlas], [idle]), false);
  assert.equal(rosterMembershipChanged([river], [idle]), true);
  assert.equal(rosterMembershipChanged([atlas, river], [river]), true);
  assert.equal(rosterMembershipChanged([river], [atlas, river]), true);
});
