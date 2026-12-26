import assert from 'node:assert/strict';
import test from 'node:test';
import { extensionInstances } from '../src/features/extensions/views/instances.ts';

test('service assignment is stable across refresh and never borrows another owner for configuration', () => {
  const local = {name:'记忆', management:'supervised',controlNamespaces:['local']};
  const cloud = {name:'记忆', management:'external',controlNamespaces:['cloud']};
  const services = ['cloud','local','other'].map(namespace=>({namespace}));
  const instances = extensionInstances(services,[cloud,local]);
  assert.deepEqual(instances,extensionInstances(services.reverse(),[local,cloud]));
  assert.deepEqual(instances.map(r => r.namespace),['local','cloud','other']);
  assert.equal(instances[0].extension,local);
  assert.equal(instances[1].extension,cloud);
  assert.notEqual(instances[0].label, instances[1].label);
  assert.equal(instances[2].extension,null);
});
