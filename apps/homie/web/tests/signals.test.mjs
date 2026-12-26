import assert from 'node:assert/strict';
import test from 'node:test';
import { newSignals } from '../src/features/extensions/signals.ts';

test('same-size rollover delivers an emergency before a newer unrelated signal exactly once', () => {
  const selected = new Set(['robot', 'todo']);
  const old = [{ id: '1' }, { id: '2' }, { id: '3' }];
  const emergency = { id: '4', name: 'robot.session.emergency' };
  const todo = { id: '5', name: 'todo.changed' };
  const batch = [{ id: '3' }, emergency, todo];
  assert.deepEqual(newSignals(old, batch, selected), [emergency, todo]);
  assert.deepEqual(newSignals(old, [...batch, emergency], selected), [emergency, todo]);
  assert.deepEqual(
    newSignals(
      batch,
      batch.map((item) => ({ ...item })),
      selected,
    ),
    [],
  );
  assert.deepEqual(newSignals(batch, [], selected), []);
});

test('the selected instance refreshes independently of the default and similarly named instances', () => {
  const family = { id: '1', name: 'family.list.changed' };
  const sibling = { id: '2', name: 'family-2.list.changed' };
  const standard = { id: '3', name: 'todo.list.changed' };
  const batch = [family, sibling, standard];
  assert.deepEqual(newSignals([], batch, new Set(['family'])), [family]);
  assert.deepEqual(newSignals([], batch, new Set()), []);
  assert.deepEqual(newSignals([], batch, new Set(['family-2', 'family'])), [family, sibling]);
});
