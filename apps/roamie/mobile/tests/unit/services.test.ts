// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { directoryLabels } from '../../src/bridge/directoryLabels';
import { serviceDirectoryRows, serviceKind, todoFieldValue } from '../../src/bridge/services';
import type { Service } from '../../src/bridge/types';
import { visibleServiceDetail } from '../../src/features/services/useServiceDetail';

test('service details follow one list snapshot even when a late result has the same row ID', () => {
  const rows = [{ id: 'one' }];
  const original = { value: rows, loading: false };
  const selection = { rows, detail: { name: 'Original' } };
  assert.equal(visibleServiceDetail(original, selection), selection.detail);
  assert.equal(visibleServiceDetail(original), undefined);
  assert.equal(visibleServiceDetail({ ...original, loading: true }, selection), undefined);
  assert.equal(visibleServiceDetail({ loading: false }, selection), undefined);

  const refreshed = { value: [...rows], loading: false };
  assert.equal(visibleServiceDetail(refreshed, selection), undefined);
  const current = { rows: refreshed.value, detail: { name: 'Current' } };
  assert.equal(visibleServiceDetail(refreshed, current), current.detail);
});

function service(contract: string, ...actions: string[]): Service {
  return { namespace: 'personal', interface: contract, actions };
}

test('daily screens match compatible service contracts independent of namespace', () => {
  assert.equal(serviceKind(service('location@1.0', 'watch', 'resolve')), 'location');
  assert.equal(
    serviceKind(
      service('push@1.0', 'status', 'register', 'update', 'presence', 'resolve', 'remove'),
    ),
    'push',
  );
  assert.equal(serviceKind(service('workspace@1.0', 'workspace.list')), 'workspace');
  assert.equal(serviceKind(service('todo@1.0', 'list')), 'todo');
  assert.equal(serviceKind(service('scheduler@1.7', 'job.list', 'job.get')), 'scheduler');
  assert.equal(serviceKind(service('memory@1.1', 'search', 'list')), 'memory');
  assert.equal(serviceKind(service('embodied@1.0', 'session.list')), 'embodied');
  assert.equal(serviceKind(service('mcp@1.2', 'list')), 'mcp');
  assert.equal(
    serviceKind(service('speech@1.1', 'preview', 'recognize', 'synthesize', 'status')),
    'speech',
  );
});

test('partial contracts and future major versions have no implicit write surface', () => {
  for (const entry of [
    service('memory@1.0', 'list'),
    service('location@1.0', 'watch'),
    service('location@2.0', 'watch', 'resolve'),
    service('push@1.0', 'status'),
    service('workspace@1.0', 'list'),
    service('todo@1.0', 'update'),
    service('speech@1.0', 'preview', 'recognize', 'synthesize', 'status'),
    service('speech@1.1', 'status', 'recognize'),
    service('constructor@1.0', 'list'),
    service('scheduler@2.0', 'job.list'),
    service('mcp@1.0-dev', 'list'),
    { ...service('other@1.0', 'list'), namespace: 'todo' },
  ])
    assert.equal(serviceKind(entry), null);
});

test('wrapped to-do fields compare and save the same single line as the service', () => {
  assert.equal(todoFieldValue('   Walk\r\n past\t  the library  '), 'Walk past the library');
  assert.equal(todoFieldValue('带上\u3000雨伞\n'), '带上 雨伞');
  assert.equal(todoFieldValue(' \r\n\t'), '');
});

test('a default device ID stays compact while duplicate display names stay distinct', () => {
  const fallbackId = 'my-greenhouse-station-471235';
  const devices = directoryLabels(
    new Map([
      [fallbackId, fallbackId],
      ['first-012345', 'Desk'],
      ['second-432100', 'Desk'],
    ]),
    { fallback: 'Device' },
  );
  assert.equal(devices.get(fallbackId), 'Device · 471235');
  assert.equal(devices.get('first-012345'), 'Desk · 012345');
  assert.equal(devices.get('second-432100'), 'Desk · 432100');
});

test('instance labels collapse only the unique conventional namespace', () => {
  const personal = service('todo@1.0', 'list');
  const standard = { ...personal, namespace: 'todo' };
  const unknown = { ...service('daily@1.0', 'list'), namespace: 'daily' };
  const labels = (...services: Service[]) =>
    serviceDirectoryRows(services).map((row) => row.detail);
  assert.deepEqual(labels(standard), [undefined]);
  assert.deepEqual(labels(personal), ['personal']);
  assert.deepEqual(labels(standard, personal, unknown), ['todo', 'personal', undefined]);
});

test('device-wide permissions appear once, without suggesting a separate grant per instance', () => {
  const personal = service('location@1.0', 'watch', 'resolve');
  const rows = serviceDirectoryRows([personal, { ...personal, namespace: 'second' }]);
  assert.deepEqual(
    rows.map((row) => [row.kind, row.detail]),
    [['location', undefined]],
  );
});

test('read-only extensions with the same readable title remain distinct', () => {
  const archive = service('archive@1.0', 'read');
  const rows = serviceDirectoryRows(
    ['my.archive', 'my-archive', 'photos'].map((namespace) => ({ ...archive, namespace })),
  );
  assert.equal(new Set(rows.map((row) => row.title)).size, 3);
  assert.equal(rows[2].title, 'photos');
});
