// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  type BotUpdate,
  botReading,
  initialReading,
  retainBotConfirmation,
} from '../../src/bridge/botReading';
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

test('a Bot decision survives streaming but cannot outlive the work the user saw', () => {
  for (const action of ['stop', 'close'] as const) {
    const decision = { action, name: 'Atlas', status: 'running' } as const;
    const delta = { ...update, timeline: JSON.stringify({ ...last, preview: { text: 'draft' } }) };
    assert.equal(retainBotConfirmation(decision, delta), decision);
    for (const change of [
      { name: 'New name' },
      { status: 'idle' },
      { status: 'closed' },
      { status: 'cancelled' },
      { connection: 'reconnecting' },
      { connection: 'disconnected' },
      { timeline: undefined },
    ] as const) {
      const expired = retainBotConfirmation(decision, { ...update, ...change });
      assert.equal(expired, undefined);
      assert.equal(retainBotConfirmation(expired, update), undefined);
    }
  }
  const idle = { ...update, status: 'idle' } as const;
  assert.equal(
    retainBotConfirmation({ action: 'stop', name: 'Atlas', status: 'idle' }, idle),
    undefined,
  );
  assert.ok(retainBotConfirmation({ action: 'close', name: 'Atlas', status: 'idle' }, idle));
});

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

test('reopening keeps readable rows but invalidates the observer and its paging cursor', () => {
  const live = botReading(initialReading, { kind: 'snapshot', update });
  const browsing = botReading(live, { kind: 'earlier', viewport: live.viewport, page: older });
  const waiting = botReading(browsing, { kind: 'open' });
  assert.equal(waiting.live, live.live);
  assert.equal(waiting.history, older);
  assert.equal(waiting.status, undefined);
  const connecting = botReading(waiting, {
    kind: 'snapshot',
    update: {
      ...update,
      opening: 'next',
      generation: '2',
      connection: 'connecting',
      timeline: undefined,
    },
  });
  assert.equal(connecting.history, older);
  const replacement = botReading(connecting, {
    kind: 'snapshot',
    update: {
      ...update,
      opening: 'next',
      generation: '2',
      timeline: JSON.stringify({ ...last, generation: '2' }),
    },
  });
  assert.equal(replacement.live?.generation, '2');
  assert.equal(replacement.history, undefined);
  assert.equal(
    botReading(replacement, { kind: 'earlier', page: older, viewport: browsing.viewport }),
    replacement,
  );
});

test('a Bot retains its last observed name across retries without replaying a running status', () => {
  const first = botReading(initialReading, { kind: 'snapshot', update });
  const rename = { ...update, name: 'Night shift' };
  const renamed = botReading(first, { kind: 'snapshot', update: rename });
  assert.equal(renamed.name, 'Night shift');
  const failed = botReading(renamed, { kind: 'failed' });
  const reopened = botReading(failed, { kind: 'open' });
  for (const state of [failed, reopened]) {
    assert.equal(state.name, 'Night shift');
    assert.equal(state.status, undefined);
    assert.equal(state.live, undefined);
  }
  const recovered = botReading(reopened, {
    kind: 'snapshot',
    update: { ...rename, name: 'Morning shift', status: 'idle' },
  });
  assert.equal(recovered.name, 'Morning shift');
  assert.equal(recovered.status, 'idle');
});

test('a closed Bot stays closed through missing metadata, retry and out-of-date snapshots', () => {
  let state = botReading(initialReading, {
    kind: 'snapshot',
    update: { ...update, status: 'closed' },
  });
  for (const change of [
    {
      kind: 'snapshot',
      update: {
        ...update,
        status: undefined,
        name: undefined,
        connection: 'disconnected',
        timeline: undefined,
      },
    },
    { kind: 'open' },
    { kind: 'failed' },
    { kind: 'open' },
    { kind: 'snapshot', update },
  ] as const) {
    state = botReading(state, change);
    assert.equal(state.status, 'closed');
    assert.equal(state.name, 'Atlas');
  }
});
