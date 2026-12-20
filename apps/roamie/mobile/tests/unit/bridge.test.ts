// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { Request } from '../../src/bridge/actions';
import { Editor } from '../../src/bridge/editor';
import { failureTitle } from '../../src/bridge/failure';
import { connectedHome, HomeReader } from '../../src/bridge/home';
import type { Draft, Home, Session } from '../../src/bridge/types';

function unexpected(): never {
  return assert.fail('Unexpected callback');
}

function deferred<T>() {
  let publish!: (value: T) => void;
  const promise = new Promise<T>((resolve) => {
    publish = resolve;
  });
  return { promise, publish };
}

function home(generation: string, revision: number): Home {
  return {
    active: 'enrollment-1',
    progress: null,
    machines: [
      {
        instance_id: 'enrollment-1',
        source_id: 'phone',
        machine_id: 'A',
        display_name: 'Atelier',
        control: true,
      },
    ],
    bots: [],
    uploads: [],
    failure: null,
    session: { generation, revision } as Session,
  };
}

test('home matches a pairing instance, never a reused display name or a removed channel', () => {
  const view = home('5', 0);
  assert.equal(connectedHome(view)?.machine.machine_id, 'A');
  assert.equal(connectedHome({ ...view, active: 'Atelier' }), null);
  assert.equal(connectedHome({ ...view, session: null }), null);
  assert.equal(connectedHome({ ...view, machines: [] }), null);
});

test('coalesces invalidations, rejects late snapshots and accepts a lower revision after reactivation', async () => {
  const next = deferred<Home>();
  const seen: number[] = [];
  const responses = [
    next.promise,
    Promise.resolve(home('7', 3)),
    Promise.resolve(home('7', 2)),
    Promise.resolve(home('8', 1)),
  ];
  const reader = new HomeReader(
    () => responses.shift() ?? Promise.reject('extra read'),
    (view) => seen.push(view.session?.revision ?? -1),
    unexpected,
  );
  const running = reader.refresh();
  await Promise.all([reader.refresh(), reader.refresh(), reader.refresh()]);
  next.publish(home('7', 2));
  await running;
  assert.deepEqual(seen, [2, 3]);
  await reader.refresh();
  await reader.refresh();
  assert.deepEqual(seen, [2, 3, 1]);
});

test('an interrupted read retries once, withdrawal blocks publication', async () => {
  let tries = 0;
  let failures = 0;
  const reader = new HomeReader(
    async () => {
      tries++;
      throw { code: 'ERR_STALE_SESSION' };
    },
    unexpected,
    () => {
      failures++;
    },
  );
  await reader.refresh();
  assert.deepEqual([tries, failures], [2, 1]);
  const pending = deferred<Home>();
  const stopped = new HomeReader(() => pending.promise, unexpected, unexpected);
  const done = stopped.refresh();
  stopped.stop();
  pending.publish(home('8', 1));
  await done;
});

const version = '18446744073709551617';
function draft(revision = version): Draft {
  return {
    content: { text: '', attachments: [] },
    revision,
    reply_to: null,
    awaiting_receipt: false,
  };
}
test('the composer flushes the last edit and quotes against the exact preceding revision', async () => {
  const writes: unknown[] = [];
  const saved = deferred<string>();
  const send = (async (_generation: string, action: string, payload: unknown) => {
    if (action === 'open_draft') return draft();
    writes.push(payload);
    return writes.length === 1 ? saved.promise : '23';
  }) as Request;
  const editor = new Editor(send, '10', null, unexpected);
  await editor.open();
  editor.update({ text: 'A', reply_to: null });
  await Promise.resolve();
  editor.update({ text: 'AB', reply_to: null });
  editor.update({ text: 'ABC', reply_to: version });
  const receipt = editor.flush();
  saved.publish('22');
  assert.equal(await receipt, '23');
  assert.deepEqual(writes, [
    { bot_id: null, text: 'A', reply_to: null, revision: version },
    { bot_id: null, text: 'ABC', reply_to: version, revision: '22' },
  ]);
});
test('a reopened bot waits for the previous editor, other recipients can load', async () => {
  const saved = deferred<string>();
  const reads: (string | null)[] = [];
  const send = (async (_generation: string, action: string, payload: { bot_id: string | null }) => {
    if (action === 'save_draft') return saved.promise;
    reads.push(payload.bot_id);
    return draft();
  }) as Request;
  const first = new Editor(send, '11', 'A', unexpected);
  await first.open();
  first.update({ text: 'Draft', reply_to: null });
  const same = new Editor(send, '11', 'A', unexpected).open();
  await new Editor(send, '11', 'B', unexpected).open();
  await new Editor(send, '11', null, unexpected).open();
  assert.deepEqual(reads, ['A', 'B', null]);
  saved.publish('11');
  await same;
  assert.deepEqual(reads, ['A', 'B', null, 'A']);
});
test('a failed compare-and-save never authorizes a stale send', async () => {
  let saves = 0;
  const errors: unknown[] = [];
  const edit = new Editor(
    (async (_generation: string, action: string) => {
      if (action === 'open_draft') return draft();
      if (++saves === 1) throw new Error('conflict');
      return '50';
    }) as Request,
    '12',
    'B',
    (error) => errors.push(error),
  );
  await edit.open();
  edit.update({ text: 'original', reply_to: null });
  await assert.rejects(edit.flush(), /conflict/);
  edit.update({ text: 'replacement', reply_to: null });
  await assert.rejects(edit.flush(), /conflict/);
  assert.equal(errors.length, 1);
  assert.equal(saves, 1);
  await edit.open();
  assert.equal(await edit.flush(), version);
  edit.update({ text: 'confirmed', reply_to: null });
  assert.equal(await edit.flush(), '50');
});
test('the alert displays public categories, never a raw native message', () => {
  assert.equal(failureTitle({ code: 'ERR_TOKEN_REVOKED', message: 'private' }), 'expired');
  assert.equal(failureTitle({ code: 'ERR_PERMISSION_REQUIRED' }), 'permissionRequired');
  assert.equal(failureTitle(new Error('private')), 'actionFailed');
});
