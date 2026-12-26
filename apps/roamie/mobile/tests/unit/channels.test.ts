// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { channelRows } from '../../src/bridge/channels';

test('names survive filtering while history still targets the full source ID', () => {
  const items = ['tg:15550000000', 'roamie:phone-alpha', 'roamie:phone-beta', 'custom:Reading'].map(
    (source_id) => ({ source_id, online: true, last_event_at_ms: null }),
  );
  const rows = channelRows(items, 'Channel', '');
  assert.equal(rows[0].title, 'Telegram');
  assert.notEqual(rows[1].title, rows[2].title);
  assert.deepEqual(channelRows(items, 'Channel', 'NE-alPHa'), [rows[1]]);
  assert.deepEqual(channelRows(items, 'Channel', 'TELEGRAM'), [rows[0]]);
  assert.equal(rows[3].title, 'Reading');
  assert.equal(rows[2].source_id, items[2].source_id);
});
