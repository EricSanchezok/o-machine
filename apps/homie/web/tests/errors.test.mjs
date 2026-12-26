import assert from 'node:assert/strict';
import test from 'node:test';
import { bridgeFailureKind, formatBridgeError } from '../src/bridge/errors.ts';

test('raw IPC details never reach the user, even with unexpected codes', () => {
  const secret = 'synthetic-private-value';
  for (const problem of [secret, new Error(secret), { code: 'sdk', message: secret },
    { code: 'io', message: '/tmp/' + secret }, { code: '__proto__', message: secret },
    { code: 'constructor', message: secret }, { message: 123 }]) {
    const label = formatBridgeError(problem);
    assert.equal(typeof label, 'string');
    assert.ok(!label.includes(secret));
  }
  assert.equal(formatBridgeError(secret, '连接失败'), '连接失败');
});

test('service conflicts and OAuth cancellations are independent of translated display copy', () => {
  assert.equal(bridgeFailureKind({ code: 'sdk', message: 'revision_conflict' }), 'conflict');
  assert.equal(bridgeFailureKind(new Error('expected revision 2')), 'conflict');
  assert.equal(bridgeFailureKind({ code: 'sdk', message: 'loopback cancelled' }), 'cancelled');
  assert.equal(bridgeFailureKind({ code: 'unrecognized', message: 'timeout' }), 'timeout');
  assert.equal(bridgeFailureKind({ code: 'not_connected' }), 'not_connected');
});
