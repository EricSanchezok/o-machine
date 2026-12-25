// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  nextScrollAttempt,
  type ScrollProgress,
} from '../../src/features/chat/timeline/messageScroll';
import { readingPosition } from '../../src/features/chat/timeline/useConversationList';

test('short lists, keyboard resizes and bounce never offer a jump', () => {
  assert.equal(readingPosition('latest', -32, 660, 970), 'latest');
  assert.equal(readingPosition('latest', 204, 660, 652), 'latest');
  assert.equal(readingPosition('away', 265, 620, 624), 'latest');
  assert.equal(readingPosition('latest', 0, 240, 1700), 'latest');
  assert.equal(readingPosition('near', 62, 650, 1700), 'near');
});

test('the same distance threshold and hysteresis apply to both conversations', () => {
  assert.equal(readingPosition('latest', 120, 620, 1720), 'near');
  assert.equal(readingPosition('near', 162, 620, 1720), 'away');
  assert.equal(readingPosition('away', 86, 620, 1720), 'away');
  assert.equal(readingPosition('away', 10, 620, 1720), 'latest');
  assert.equal(readingPosition('near', 98, 260, 720), 'away');
  assert.equal(readingPosition('near', 141, 722, 863), 'away');
  assert.equal(readingPosition('near', 182, 1200, 2120), 'away');
});

test('a distant message survives multiple measured batches but a moving index cannot keep a search alive', () => {
  let progress: ScrollProgress | undefined;
  for (const highestMeasured of [50, 55, 65, 75, 85, 92]) {
    progress = nextScrollAttempt(progress, 92 - highestMeasured);
    assert.ok(progress);
  }
  // Passing the same unmeasured gap despite new arrivals is a stall.
  const first = nextScrollAttempt(undefined, 92 - 50);
  const second = nextScrollAttempt(first, 93 - 51);
  assert.ok(second);
  assert.equal(nextScrollAttempt(second, 94 - 52), undefined);
});

test('a measured row that never enters the viewport falls back after three checks', () => {
  const measured = nextScrollAttempt(undefined, 0);
  const stillHidden = nextScrollAttempt(measured, 0);
  assert.ok(stillHidden);
  assert.equal(nextScrollAttempt(stillHidden, 0), undefined);
});

test('even steady single-row measurement progress has a fixed end', () => {
  let progress: ScrollProgress | undefined;
  for (let i = 0; i < 12; i++) {
    progress = nextScrollAttempt(progress, 100 - i);
    assert.equal(Boolean(progress), i < 11);
  }
});
