// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { rememberRoutes, restoreCallBoundary, restoreRoutes } from '../../src/navigation/routes';

const normal = { scale: 2.625, fontScale: 1 };
const larger = { ...normal, fontScale: 1.5 };

test('only a display change within the same pairing restores an Android window', () => {
  const window = rememberRoutes('phone', normal, ['channels', { channel: 'cli:walks' }]);
  assert.deepEqual(restoreRoutes(undefined, 'phone', larger), []);
  assert.deepEqual(restoreRoutes(window, 'phone', normal), []);
  assert.deepEqual(restoreRoutes(window, 'replacement', larger), []);
  const restored = restoreRoutes(window, 'phone', larger);
  assert.deepEqual(restored, ['channels', { channel: 'cli:walks' }]);
  restored.pop();
  assert.deepEqual(restoreRoutes(window, 'phone', { ...normal, scale: 3 }), [
    'channels',
    { channel: 'cli:walks' },
  ]);
  assert.equal(rememberRoutes('phone', normal, []), undefined);
});

test('a restored Bot target leaves notification and session information behind', () => {
  const bot = {
    kind: 'bot',
    generation: 'expired',
    pairing: 'phone',
    bot_id: 'b',
    name: 'Atlas',
    status: 'idle',
    updated_at_ms: 1,
    status_note: 'private',
  } as const;
  const window = rememberRoutes('phone', normal, ['bots', { bot }]);
  const path = ['bots', { bot: { bot_id: 'b', name: 'Atlas', status: 'idle' } }];
  assert.deepEqual(window?.stack, path);
  assert.deepEqual(restoreRoutes(window, 'phone', larger), path);
});

test('the outer directory can reopen without reusing a ticket or stale service actions', () => {
  assert.equal(rememberRoutes('phone', normal, ['pair']), undefined);
  const pairing = rememberRoutes('phone', normal, ['machines', 'pair']);
  assert.deepEqual(restoreRoutes(pairing, 'phone', larger), ['machines']);
  const service = { namespace: 'tasks', interface: 'todo@1.0', actions: ['update'] };
  const catalog = rememberRoutes('phone', normal, [
    'profile',
    'services',
    { service, kind: 'todo' },
  ]);
  assert.deepEqual(restoreRoutes(catalog, 'phone', larger), ['profile', 'services']);
});

test('a voice call preserves its caption boundary only across a display change on the voice route', () => {
  const boundary = { eventId: '42' };
  const activeCall = rememberRoutes('phone', normal, ['voice'], boundary);
  assert.deepEqual(restoreRoutes(activeCall, 'phone', larger), ['voice']);
  assert.deepEqual(restoreCallBoundary(activeCall, 'phone', larger), boundary);
  assert.equal(restoreCallBoundary(activeCall, 'phone', normal), undefined);
  assert.equal(restoreCallBoundary(activeCall, 'other', larger), undefined);

  const nonVoice = rememberRoutes('phone', normal, ['settings'], boundary);
  assert.equal(restoreCallBoundary(nonVoice, 'phone', larger), undefined);
});
