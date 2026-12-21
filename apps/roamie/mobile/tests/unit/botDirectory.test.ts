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
  const names = botDisplayNames([river, { ...atlas, name: '主对话' }], '主对话');
  assert.equal(names.get('river'), 'River');
  assert.equal(names.get('atlas'), '主对话 · atlas');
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
