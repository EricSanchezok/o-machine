// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { detailsScrollOffset } from '../../src/features/chat/timeline/useConversationList';

const frame = { top: 80, height: 650 };
const heading = { top: 220, height: 60 };
const offset = 900;

test('an expansion moves the heading only as far as needed to show the last action', () => {
  for (const [height, expectedTop] of [
    [320, 220],
    [570, 160],
    [650, 80],
    [900, 80],
  ] as const) {
    const expanded = { top: heading.top + heading.height - height, height };
    const next = detailsScrollOffset(heading, expanded, frame, offset);
    const visibleTop = expanded.top + next - offset;
    assert.equal(visibleTop, expectedTop);
    if (height <= frame.height) assert.ok(visibleTop + height <= frame.top + frame.height);
  }
});

test('collapse preserves the reading position without scrolling past the newest message', () => {
  const expanded = { top: 80, height: 640 };
  const collapsed = { top: 660, height: 60 };
  assert.equal(detailsScrollOffset(expanded, collapsed, frame, offset), 320);
  assert.equal(detailsScrollOffset(expanded, collapsed, frame, 100), 0);
});
