// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  adjustTime,
  clockTime,
  type NotificationDirectory,
  notificationOptions,
  toggleBot,
} from '../../src/bridge/notifications';

function directory(): NotificationDirectory {
  return {
    device: {
      channel: { machine_id: 'lab', source_id: 'paired' },
      registration: 'unregistered',
      namespace: null,
      provider: null,
      expires_at_ms: null,
      preferences: { replies: true, followed_bots: [], quiet_hours: null },
    },
    instances: [{ namespace: 'push', trusted_origin: 'https://relay.example', configured: true }],
    permitted: true,
    automatic: [],
    distributors: ['org.example.distributor'],
  };
}

test('no Google services still permits an explicitly selected distributor', () => {
  const available = directory();
  assert.deepEqual(notificationOptions(available).channels, available.distributors);
  available.distributors = [];
  assert.equal(notificationOptions(available).unavailable, 'notificationNoChannel');
  available.automatic = ['vivo', 'fcm'];
  assert.deepEqual(notificationOptions(available).channels, [null]);
  available.instances[0].trusted_origin = null;
  assert.equal(notificationOptions(available).unavailable, 'notificationUntrusted');
  available.instances[0].configured = false;
  assert.equal(notificationOptions(available).unavailable, 'notificationNoRelay');
});

test('lost channel and broker cannot silently fall back to another distributor or machine service', () => {
  const available = directory();
  available.selectedNamespace = 'push';
  available.selectedProvider = 'unified_push';
  available.selectedDistributor = 'org.example.old';
  available.automatic = ['fcm'];
  const view = notificationOptions(available);
  assert.equal(view.bound, true);
  assert.equal(view.lockedChannel, 'org.example.old');
  assert.equal(view.unavailable, 'notificationNoChannel');
  available.instances[0].namespace = 'replacement';
  assert.equal(notificationOptions(available).unavailable, 'notificationUntrusted');
  available.offline = true;
  assert.equal(notificationOptions(available).unavailable, 'notificationOffline');
});

test('system permission, platform request, proof and registered device are separate states', () => {
  const value = directory();
  value.transport = 'requesting';
  assert.equal(notificationOptions(value).message, 'notificationWorking');
  value.transport = 'ready';
  value.device.registration = 'registering';
  assert.equal(notificationOptions(value).pending, true);
  assert.equal(notificationOptions(value).registered, false);
  value.transport = 'failed';
  assert.equal(notificationOptions(value).pending, false);
  value.transport = 'ready';
  value.device.registration = 'registered';
  assert.equal(notificationOptions(value).registered, true);
  value.permitted = false;
  assert.equal(notificationOptions(value).message, 'notificationPermission');
  assert.equal(notificationOptions(value).registered, false);
});

test('quiet hours wrap independently and subscriptions use stable Bot IDs', () => {
  assert.equal(clockTime(adjustTime(23 * 60 + 55, 'hour', 1)), '00:55');
  assert.equal(clockTime(adjustTime(0, 'minute', -1)), '00:55');
  assert.equal(clockTime(adjustTime(0, 'hour', -1)), '23:00');
  assert.equal(clockTime(adjustTime(55, 'minute', 1)), '00:00');
  const original = ['first'];
  const both = toggleBot(original, 'second');
  assert.deepEqual(original, ['first']);
  assert.deepEqual(toggleBot(both, 'first'), ['second']);
});
