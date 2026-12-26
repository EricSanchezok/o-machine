import assert from 'node:assert/strict';
import test from 'node:test';
import { activePairingKey, sameSession } from '../src/bridge/machineScope.ts';

const a = { session: 'one', activeMachine: 'work', machines: [
  { name: 'work', label: 'Desk', machineId: 'a', sourceId: 'app' },
  { name: 'home', label: 'Desk', machineId: 'b', sourceId: 'app' },
] };

test('drafts stay on the same pairing across reconnect, late replies do not', () => {
  const reconnect = { ...a, session: 'two' };
  assert.equal(activePairingKey(a), activePairingKey(reconnect));
  assert.equal(sameSession(a, reconnect), false);
  assert.equal(sameSession(a, { ...a, connection: 'offline' }), true);
});

test('two machines with one display label and a re-paired alias have separate editors', () => {
  for (const other of [
    { ...a, activeMachine: 'home' },
    { ...a, machines: [{...a.machines[0], sourceId: 'other'}] },
    { ...a, machines: [{...a.machines[0], machineId: 'c'}] },
    { ...a, activeMachine: null },
  ]) {
    assert.notEqual(activePairingKey(a), activePairingKey(other));
    assert.equal(sameSession(a, other), false);
  }
});
