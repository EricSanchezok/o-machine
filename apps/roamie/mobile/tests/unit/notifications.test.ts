// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  adjustTime,
  clockTime,
  type NotificationDirectory,
  notificationOffer,
  notificationOptions,
  notificationRefreshAt,
  notificationRefreshDelay,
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
    permission: 'granted',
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
  value.automatic = ['fcm'];
  value.device.registration = 'registering';
  assert.equal(notificationOptions(value).pending, true);
  assert.equal(notificationOptions(value).registered, false);
  value.transport = 'failed';
  assert.equal(notificationOptions(value).pending, false);
  value.transport = 'ready';
  value.device.registration = 'registered';
  assert.equal(notificationOptions(value).registered, true);
  value.permission = 'blocked';
  assert.equal(notificationOptions(value).message, 'notificationPermission');
  assert.equal(notificationOptions(value).registered, false);
});

test('an OS block opens system notification settings even without a reminder timestamp', () => {
  const current = directory();
  current.automatic = ['huawei'];
  current.initialGrant = true;
  current.permission = 'undetermined';
  assert.equal(notificationOffer(current), 'enable');
  current.permission = 'blocked';
  assert.equal(notificationOffer(current), 'settings');
  current.selectedProvider = 'huawei';
  current.device.registration = 'registered';
  assert.equal(notificationOptions(current).needsSettings, true);
  assert.equal(notificationOffer(current), 'settings');
  current.permission = 'granted';
  assert.equal(notificationOffer(current), undefined);
});

test('a stalled challenge becomes retryable and a late proof still wins', () => {
  const current = directory();
  current.automatic = ['huawei'];
  current.selectedProvider = 'huawei';
  current.selectedNamespace = 'push';
  current.transport = 'ready';
  current.device.registration = 'registering';
  current.device.verification_retry_at_ms = 45000;
  assert.equal(notificationOffer(current, 44999), undefined);
  assert.equal(notificationOptions(current, 44999).message, 'notificationVerify');
  current.transport = 'failed';
  assert.equal(notificationOptions(current, 44999).message, 'notificationUncertain');
  assert.equal(notificationOptions(current, 45000).message, 'notificationDelayed');
  assert.equal(notificationOffer(current, 45000), 'retry');
  current.device.registration = 'registered';
  assert.equal(notificationOptions(current, 45001).message, 'notificationReady');
  assert.equal(notificationOffer(current, 45001), undefined);
});

test('a reopened page observes each deadline even when the original provider callback is lost', () => {
  const value = directory();
  value.automatic = ['huawei'];
  value.selectedProvider = 'huawei';
  value.selectedNamespace = 'push';
  value.transport = 'requesting';
  value.addressDeadline = 30_000;
  assert.equal(notificationRefreshAt(value, 28_990), 30_000);
  assert.equal(notificationOffer(value, 28_990), undefined);
  // The snapshot itself may arrive late. Ask native for the terminal SDK state.
  assert.equal(notificationRefreshAt(value, 30_001), 30_000);
  value.transport = 'failed';
  assert.equal(notificationRefreshAt(value, 30_001), undefined);
  assert.equal(notificationOffer(value, 30_001), 'retry');

  value.transport = 'ready';
  value.device.registration = 'registering';
  value.device.verification_retry_at_ms = 75_000;
  value.reminderAt = 85_000;
  assert.equal(notificationRefreshAt(value, 45_000), 75_000);
  assert.equal(notificationRefreshAt(value, 75_000), 85_000);
  assert.equal(notificationOffer(value, 75_000), undefined);
  assert.equal(notificationOffer(value, 85_000), 'retry');
  assert.equal(notificationRefreshAt(value, 85_000), undefined);
});

test('only a new grant on one trusted automatic route activates without another tap', () => {
  const current = directory();
  current.automatic = ['huawei'];
  assert.equal(notificationOffer(current), 'enable');
  current.initialGrant = true;
  assert.equal(notificationOffer(current), 'automatic');
  current.instances.push({ ...current.instances[0], namespace: 'team' });
  assert.equal(notificationOffer(current), 'choose');
  current.instances.pop();
  current.reminderAt = 1234;
  assert.equal(notificationOffer(current, 1233), undefined);
  current.permission = 'blocked';
  assert.equal(notificationOffer(current, 1234), 'settings');
  current.reminderAt = -1;
  assert.equal(notificationOffer(current, Number.MAX_SAFE_INTEGER), undefined);
  current.reminderAt = 0;
  current.permission = 'granted';
  current.automatic = [];
  assert.equal(notificationOffer(current), 'choose');
  current.selectedProvider = 'huawei';
  current.automatic = ['fcm'];
  assert.equal(notificationOptions(current).unavailable, 'notificationNoChannel');
});

test('a local grant cannot advertise delivery through a replacement relay or offline service', () => {
  const value = directory();
  value.selectedProvider = 'unified_push';
  value.selectedDistributor = value.distributors[0];
  value.device.namespace = 'push';
  value.device.registration = 'service_changed';
  const changed = notificationOptions(value);
  assert.equal(changed.bound, true);
  assert.equal(changed.registered, false);
  assert.equal(changed.unavailable, 'notificationServiceChanged');
  assert.equal(changed.message, changed.unavailable);

  value.device.registration = 'registered';
  value.offline = true;
  const offline = notificationOptions(value);
  assert.equal(offline.registered, false);
  assert.equal(offline.message, 'notificationOffline');
  value.offline = false;
  value.distributors = [];
  assert.equal(notificationOptions(value).message, 'notificationNoChannel');
});

test('undetermined OS permission never advertises a registered device as ready', () => {
  const value = directory();
  value.automatic = ['apns'];
  value.permission = 'undetermined';
  value.device.namespace = 'push';
  value.device.provider = 'apns';
  value.device.registration = 'registered';
  const view = notificationOptions(value);
  assert.equal(view.registered, false);
  assert.equal(view.needsSettings, false);
  assert.equal(view.message, 'notificationRenew');
  assert.equal(notificationOffer(value, Date.now(), view), 'retry');
});

test('refresh delays clamp multi-day waits and apply a backoff floor when overdue', () => {
  const now = 100_000;
  assert.equal(notificationRefreshDelay(now + 2_000, now), 2_100);
  assert.equal(notificationRefreshDelay(now + 10 * 86_400_000, now), 3 * 86_400_000 + 100);
  assert.equal(notificationRefreshDelay(now, now), 500);
  assert.equal(notificationRefreshDelay(now - 5_000, now), 500);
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

test('relay selection preserves ports, insecure local schemes and ambiguous installation names', () => {
  const input = directory();
  input.instances.push(
    { ...input.instances[0], namespace: 'personal' },
    { ...input.instances[0], namespace: 'remote', trusted_origin: 'https://relay.example:8443' },
    { ...input.instances[0], namespace: 'local', trusted_origin: 'http://127.0.0.1:1234' },
  );
  assert.deepEqual(
    notificationOptions(input).brokers.map(({ title, detail }) => [title, detail]),
    [
      ['relay.example', 'push'],
      ['relay.example', 'personal'],
      ['relay.example:8443', undefined],
      ['http://127.0.0.1:1234', undefined],
    ],
  );
  assert.equal(notificationOffer(input), 'choose');
});
