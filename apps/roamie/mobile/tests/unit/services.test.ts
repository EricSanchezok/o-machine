// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { serviceDirectoryRows, serviceKind } from '../../src/bridge/services';
import type { Service } from '../../src/bridge/types';

function service(contract: string, ...actions: string[]): Service {
  return { namespace: 'personal', interface: contract, actions };
}

test('daily screens match compatible service contracts independent of namespace', () => {
  assert.equal(serviceKind(service('todo@1.0', 'list')), 'todo');
  assert.equal(serviceKind(service('scheduler@1.7', 'job.list', 'job.get')), 'scheduler');
  assert.equal(serviceKind(service('memory@1.1', 'search', 'list')), 'memory');
  assert.equal(serviceKind(service('embodied@1.0', 'session.list')), 'embodied');
  assert.equal(serviceKind(service('mcp@1.2', 'list')), 'mcp');
  assert.equal(
    serviceKind(service('speech@1.0', 'preview', 'recognize', 'synthesize', 'status')),
    'speech',
  );
});

test('partial contracts and future major versions have no implicit write surface', () => {
  for (const entry of [
    service('memory@1.0', 'list'),
    service('todo@1.0', 'update'),
    service('speech@1.1', 'status', 'recognize'),
    service('constructor@1.0', 'list'),
    service('scheduler@2.0', 'job.list'),
    service('mcp@1.0-dev', 'list'),
    { ...service('other@1.0', 'list'), namespace: 'todo' },
  ])
    assert.equal(serviceKind(entry), null);
});

test('instance labels collapse only the unique conventional namespace', () => {
  const personal = service('todo@1.0', 'list');
  const standard = { ...personal, namespace: 'todo' };
  const unknown = { ...service('daily@1.0', 'list'), namespace: 'daily' };
  const labels = (...services: Service[]) =>
    serviceDirectoryRows(services).map((row) => row.detail);
  assert.deepEqual(labels(standard), [undefined]);
  assert.deepEqual(labels(personal), ['personal']);
  assert.deepEqual(labels(standard, personal, unknown), ['todo', 'personal', 'daily@1.0']);
});
