// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { type BotUpdate, botReading, initialReading } from '../../src/bridge/botReading';
import type { Timeline } from '../../src/bridge/types';

const last: Timeline = {
  bot_id: 'atlas',
  generation: '1',
  rows: [],
  next_before: '40',
  preview: null,
};
const older = { ...last, next_before: '10' };
const update: BotUpdate = {
  generation: '1',
  bot: 'atlas',
  opening: 'first',
  connection: 'connected',
  name: 'Atlas',
  status: 'running',
  timeline: JSON.stringify(last),
};

test('a delayed history page cannot restore a cleared, replaced or released timeline', () => {
  const live = botReading(initialReading, { kind: 'snapshot', update });
  const browsing = botReading(live, { kind: 'earlier', viewport: live.viewport, page: older });
  const late = { kind: 'earlier', viewport: browsing.viewport, page: older } as const;
  assert.equal(browsing.history, older);
  const revoked = botReading(browsing, {
    kind: 'snapshot',
    update: {
      ...update,
      connection: 'disconnected',
      timeline: undefined,
    },
  });
  assert.equal(revoked.history, undefined);
  assert.equal(revoked.live, undefined);
  const reopened = botReading(botReading(revoked, { kind: 'open' }), { kind: 'snapshot', update });
  for (const state of [
    revoked,
    reopened,
    botReading(browsing, { kind: 'failed' }),
    botReading(browsing, { kind: 'latest' }),
  ]) {
    assert.equal(botReading(state, late), state);
  }
  for (const page of [
    { ...older, bot_id: 'other' },
    { ...older, generation: '2' },
  ]) {
    assert.equal(botReading(browsing, { ...late, page }), browsing);
  }
});

test('transient reconnect can keep an authorized page but cannot cross a Bot boundary', () => {
  const live = botReading(initialReading, { kind: 'snapshot', update });
  const browsing = botReading(live, { kind: 'earlier', viewport: live.viewport, page: older });
  const waiting = botReading(browsing, {
    kind: 'snapshot',
    update: { ...update, connection: 'reconnecting' },
  });
  assert.equal(waiting.history, older);
  const invalid = botReading(waiting, { kind: 'snapshot', update: { ...update, bot: 'other' } });
  assert.equal(invalid.connection, 'disconnected');
  assert.equal(invalid.history, undefined);
  assert.equal(invalid.live, undefined);
});
