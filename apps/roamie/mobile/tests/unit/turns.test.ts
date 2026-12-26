// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import { test } from 'node:test';
import type { Turn } from '../../src/bridge/types';
import { placeTurns, replyProgress } from '../../src/features/chat/timeline/turns';

const first = '9007199254740992';
const next = '9007199254740993';
const shared: Turn = {
  turn_id: first,
  trigger_event_ids: ['9', first, next, '18446744073709551614'],
  steps: [],
  has_other_triggers: true,
  steps_truncated: false,
  failed: false,
};

test('a grouped turn is shown once at its newest visible input with the exact stop permission', () => {
  const local = { ...shared, turn_id: next, trigger_event_ids: [next], has_other_triggers: false };
  const turns = [shared, local];
  const messages = [{ event_id: first }, { event_id: next }];
  assert.deepEqual(placeTurns({ turns, messages, cancellable_turn_ids: [next] }), [
    { turn: shared, anchor: next, canStop: false },
    { turn: local, anchor: next, canStop: true },
  ]);
  assert.equal(placeTurns({ turns, messages, cancellable_turn_ids: [] })[1].canStop, false);
});

test('a trimmed turn remains available in Activity without borrowing an unrelated input', () => {
  assert.deepEqual(
    placeTurns({ turns: [shared], messages: [{ event_id: '12' }], cancellable_turn_ids: [] }),
    [{ turn: shared, anchor: undefined, canStop: false }],
  );
  const [restored] = placeTurns({
    turns: [shared],
    messages: [{ event_id: first }],
    cancellable_turn_ids: [],
  });
  assert.equal(restored.anchor, first);
});

test('reply summaries never invent step names or claim a completed reply', () => {
  assert.equal(replyProgress({ ...shared, steps: ['running'] }), 'sharedTurn');
  const local: Turn = { ...shared, has_other_triggers: false, steps: ['succeeded'] };
  assert.equal(replyProgress(local), 'preparingReply');
  assert.equal(replyProgress({ ...local, steps: ['running', 'staged'] }), 'workingOnReply');
  assert.equal(replyProgress({ ...local, steps: ['staged'] }), 'staged');
  assert.equal(replyProgress({ ...local, steps_truncated: true }), 'workingOnReply');
  assert.equal(replyProgress({ ...local, failed: true }), 'failed');
});
