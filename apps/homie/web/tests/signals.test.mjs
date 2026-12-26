import assert from 'node:assert/strict';
import test from 'node:test';
import { newSignals } from '../src/features/extensions/signals.ts';

test('same-size rollover delivers an emergency before a newer unrelated signal exactly once', () => {
  const old = [{ id: '1' }, { id: '2' }, { id: '3' }];
  const emergency = { id: '4', name: 'robot.session.emergency' };
  const todo = { id: '5', name: 'todo.changed' };
  const batch = [{ id: '3' }, emergency, todo];
  assert.deepEqual(newSignals(old, batch), [emergency, todo]);
  assert.deepEqual(newSignals(old, [...batch, emergency]), [emergency, todo]);
  assert.deepEqual(newSignals(batch, batch.map((item) => ({ ...item }))), []);
  assert.deepEqual(newSignals(batch, []), []);
});
