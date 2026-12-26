import assert from 'node:assert/strict';
import test from 'node:test';
import { capabilityPatch, selectedCapabilities } from '../src/features/bots/capabilities.ts';

const catalog = [{ name: 'files', isWorkspace: true }, { name: 'mail', isWorkspace: false }];

test('project changes preserve existing grants before and after catalog hydration', () => {
  const all = { kind: 'all' };
  assert.deepEqual(selectedCapabilities(all, [], null), []);
  assert.deepEqual(selectedCapabilities(all, catalog, null), ['mail']);
  for (const bound of [true, false]) {
    assert.deepEqual(capabilityPatch(null, bound), { capabilityGroups: null, clearCapabilityRestriction: false });
  }
});

test('allow lists retain offline grants and a refreshed catalog cannot overwrite edits', () => {
  const scope = { kind: 'allow_list', groups: ['files', 'mail', 'offline'] };
  assert.deepEqual(selectedCapabilities(scope, catalog, null), ['mail', 'offline']);
  const edit = { kind: 'selected', groups: ['offline'] };
  assert.deepEqual(selectedCapabilities(scope, [], edit), ['offline']);
  assert.deepEqual(capabilityPatch(edit, true).capabilityGroups, ['offline']);
  assert.deepEqual(capabilityPatch({ kind: 'selected', groups: [] }, false).capabilityGroups, []);
  assert.equal(capabilityPatch({ kind: 'all' }, false).clearCapabilityRestriction, true);
  assert.equal(capabilityPatch({ kind: 'all' }, true).clearCapabilityRestriction, false);
});
