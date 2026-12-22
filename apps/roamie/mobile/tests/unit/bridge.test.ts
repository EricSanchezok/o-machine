// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { Editor } from '../../src/bridge/editor';
import { failureTitle } from '../../src/bridge/failure';
import {
  connectedHome,
  HomeReader,
  isSelectableMachine,
  labelMachines,
} from '../../src/bridge/home';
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
        label: 'Atelier',
        control: true,
        blocked_outbox_count: null,
      },
    ],
    bots: [],
    uploads: [],
    failure: null,
    session: { generation, revision } as Session,
  };
}

test('name collisions reveal the channel and machine without renumbering on reorder', () => {
  const phone = home('5', 0).machines[0];
  const tablet = { ...phone, instance_id: 'tablet', source_id: 'tablet', display_name: 'atelier' };
  const remote = { ...phone, instance_id: 'other', machine_id: 'om1_otherabc123' };
  const twin = { ...phone, instance_id: 'twin', machine_id: 'om1_twinabc123' };
  const solo = { ...phone, instance_id: 'one', machine_id: 'B', display_name: 'Foundry' };
  const pairings = [phone, tablet, remote, twin, solo];
  const labeled = labelMachines(pairings);
  assert.deepEqual(
    labeled.map(({ label }) => label),
    [
      'Atelier · phone · A',
      'atelier · tablet · A',
      'Atelier · om1_otherabc123',
      'Atelier · om1_twinabc123',
      'Foundry',
    ],
  );
  assert.deepEqual(labelMachines([...pairings].reverse()).reverse(), labeled);
  assert.equal(labelMachines([phone])[0].label, 'Atelier');
  assert.deepEqual(
    labelMachines([phone, tablet]).map(({ label }) => label),
    ['Atelier · phone', 'atelier · tablet'],
  );
  assert.equal(labelMachines([phone, remote])[1].label, 'Atelier · abc123');
});

test('an expired connection cannot rename a new pairing to the same machine', () => {
  const phone = home('5', 0).machines[0];
  const old = { ...phone, instance_id: 'past', source_id: 'first', blocked_outbox_count: 0 };
  const waiting = { ...old, instance_id: 'other', source_id: 'second', blocked_outbox_count: 1 };
  assert.deepEqual(
    labelMachines([old, phone]).map((item) => item.label),
    ['Atelier', 'Atelier'],
  );
  const labeled = labelMachines([old, waiting, phone]);
  assert.deepEqual(
    labeled.map((item) => item.label),
    ['Atelier · first', 'Atelier · second', 'Atelier'],
  );
  assert.deepEqual(
    labeled.filter(isSelectableMachine).map((item) => item.instance_id),
    [phone.instance_id],
  );
});

test('unnamed machines keep their copyable identity outside the conversation title', () => {
  const base = home('5', 0).machines[0];
  const id = 'om1_synthetic000001';
  const unnamed = { ...base, machine_id: id, display_name: id };
  const named = {
    ...base,
    machine_id: 'om1_other000002',
    instance_id: 'two',
    display_name: 'O-Machine',
  };
  const [solo] = labelMachines([unnamed]);
  assert.equal(solo.label, 'O-Machine');
  assert.equal(solo.machine_id, id);
  assert.equal(solo.display_name, id);
  assert.equal(labelMachines([{ ...unnamed, display_name: '  ' }])[0].label, solo.label);
  assert.deepEqual(
    labelMachines([unnamed, named]).map((item) => item.label),
    ['O-Machine · 000001', 'O-Machine · 000002'],
  );
});

test('home matches a pairing instance, never a reused display name or a removed channel', () => {
  const view = home('5', 0);
  assert.equal(connectedHome(view)?.machine.machine_id, 'A');
  assert.equal(connectedHome({ ...view, active: 'Atelier' }), null);
  assert.equal(connectedHome({ ...view, session: null }), null);
  assert.equal(connectedHome({ ...view, machines: [] }), null);
  for (const count of [0, 1]) {
    const machines = view.machines.map((item) => ({ ...item, blocked_outbox_count: count }));
    assert.equal(connectedHome({ ...view, machines }), null);
  }
});

test('closed pairings stay out of machine choices and share recipients even with an empty queue', () => {
  const available = home('5', 0).machines[0];
  const closed = [0, 3].map((count) => ({ ...available, blocked_outbox_count: count }));
  assert.equal(closed.some(isSelectableMachine), false);
  assert.deepEqual([...closed, available].filter(isSelectableMachine), [available]);
});

test('early foreground events wait for initialization and cannot restart a retired reader', async () => {
  const seen: number[] = [];
  const reader = new HomeReader(
    async () => home('1', 7),
    (view) => seen.push(view.session?.revision ?? -1),
    unexpected,
  );
  await Promise.all([reader.refresh(), reader.refresh()]);
  assert.deepEqual(seen, []);
  await reader.start();
  await reader.start();
  assert.deepEqual(seen, [7]);
  reader.stop();
  await reader.start();
  await reader.refresh();
  assert.deepEqual(seen, [7]);
  const retired = new HomeReader(unexpected, unexpected, unexpected);
  retired.stop();
  await retired.start();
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
  const running = reader.start();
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
  await reader.start();
  assert.deepEqual([tries, failures], [2, 1]);
  const pending = deferred<Home>();
  const stopped = new HomeReader(() => pending.promise, unexpected, unexpected);
  const done = stopped.start();
  stopped.stop();
  pending.publish(home('8', 1));
  await done;
});

const version = '18446744073709551617';
function draft(revision = version): Draft {
  return {
    text: '',
    revision,
    replyTo: null,
    awaitingReceipt: false,
  };
}
test('the composer flushes the last edit and quotes against the exact preceding revision', async () => {
  const writes: unknown[] = [];
  const saved = deferred<string>();
  const editor = new Editor(
    {
      openDraft: async () => draft(),
      saveDraft: async (instance, bot, revision, text, replyTo) => {
        writes.push({ instance, bot, revision, text, replyTo });
        return writes.length === 1 ? saved.promise : '23';
      },
    },
    '10',
    null,
    unexpected,
  );
  await editor.open();
  editor.update({ text: 'A', replyTo: null });
  await Promise.resolve();
  editor.update({ text: 'AB', replyTo: null });
  editor.update({ text: 'ABC', replyTo: version });
  const receipt = editor.flush();
  saved.publish('22');
  assert.equal(await receipt, '23');
  assert.deepEqual(writes, [
    { instance: '10', bot: null, text: 'A', replyTo: null, revision: version },
    { instance: '10', bot: null, text: 'ABC', replyTo: version, revision: '22' },
  ]);
});
test('a reopened bot waits for the previous editor, other recipients can load', async () => {
  const saved = deferred<string>();
  const reads: unknown[] = [];
  const send = {
    async openDraft(instance: string, bot: string | null) {
      reads.push([instance, bot]);
      return draft();
    },
    async saveDraft() {
      return saved.promise;
    },
  };
  const first = new Editor(send, '11', 'A', unexpected);
  await first.open();
  first.update({ text: 'Draft', replyTo: null });
  const same = new Editor(send, '11', 'A', unexpected).open();
  await new Editor(send, '11', 'B', unexpected).open();
  await new Editor(send, '11', null, unexpected).open();
  await new Editor(send, '12', 'A', unexpected).open();
  assert.deepEqual(reads, [
    ['11', 'A'],
    ['11', 'B'],
    ['11', null],
    ['12', 'A'],
  ]);
  saved.publish('11');
  await same;
  assert.deepEqual(reads, [
    ['11', 'A'],
    ['11', 'B'],
    ['11', null],
    ['12', 'A'],
    ['11', 'A'],
  ]);
});
test('a reopened recipient waits for delivery and recovers an uncertain receipt', async () => {
  for (const failure of [false, true]) {
    let stored = draft();
    const store = {
      openDraft: async () => stored,
      saveDraft: async () => '40',
    };
    const first = new Editor(store, '12', 'recipient', unexpected);
    await first.open();
    const receipt = deferred<void>();
    const pending = first.submit(async (revision) => {
      assert.equal(revision, version);
      await receipt.promise;
      stored = failure ? { ...draft(), awaitingReceipt: true } : draft('50');
      if (failure) throw new Error('missing receipt');
    });
    assert.equal(first.update({ text: 'late input', replyTo: null }), false);
    const reopened = new Editor(store, '12', 'recipient', unexpected).open();
    const unrelated = await new Editor(store, '12', 'other', unexpected).open();
    assert.equal(unrelated.revision, version);
    await assert.rejects(
      first.submit(async () => {}),
      /in progress/,
    );
    receipt.publish();
    if (failure) await assert.rejects(pending, /missing receipt/);
    else await pending;
    assert.deepEqual(await reopened, stored);
  }
});

test('a failed compare-and-save never authorizes a stale send', async () => {
  let saves = 0;
  const errors: unknown[] = [];
  const edit = new Editor(
    {
      openDraft: async () => draft(),
      saveDraft: async () => {
        if (++saves === 1) throw new Error('conflict');
        return '50';
      },
    },
    '12',
    'B',
    (error) => errors.push(error),
  );
  await edit.open();
  edit.update({ text: 'original', replyTo: null });
  await assert.rejects(edit.flush(), /conflict/);
  edit.update({ text: 'replacement', replyTo: null });
  await assert.rejects(edit.flush(), /conflict/);
  assert.equal(errors.length, 1);
  assert.equal(saves, 1);
  await edit.open();
  assert.equal(await edit.flush(), version);
  edit.update({ text: 'confirmed', replyTo: null });
  assert.equal(await edit.flush(), '50');
});
test('an operation refusal does not claim this is a conversation-only or expired pairing', () => {
  assert.equal(failureTitle({ code: 'ERR_PERMISSION_DENIED', message: 'private' }), 'accessDenied');
  assert.equal(failureTitle('authentication_expired'), 'expired');
  assert.equal(failureTitle({ code: 'ERR_CONNECTION_UNAVAILABLE' }), 'networkRequired');
});

test('the alert displays public categories, never a raw native message', () => {
  assert.equal(failureTitle({ code: 'ERR_ALREADY_PAIRED' }), 'alreadyPaired');
  assert.equal(failureTitle({ code: 'ERR_INVALID_PAIRING_TICKET' }), 'badTicket');
  assert.equal(failureTitle({ code: 'ERR_PAIRING_TICKET_EXPIRED' }), 'expiredTicket');
  assert.equal(failureTitle({ code: 'ERR_TOKEN_REVOKED', message: 'private' }), 'expired');
  assert.equal(failureTitle({ code: 'ERR_PERMISSION_REQUIRED' }), 'permissionRequired');
  assert.equal(failureTitle({ code: 'ERR_CANCELLATION_UNAVAILABLE' }), 'turnUnavailable');
  assert.equal(failureTitle({ code: 'ERR_MEDIA_TOO_LARGE' }), 'mediaTooLarge');
  assert.equal(failureTitle('invalid_attachment'), 'invalidMedia');
  assert.equal(failureTitle('recording_not_ready'), 'recordingNotReady');
  assert.equal(failureTitle('audio_output_lost'), 'audioOutputLost');
  assert.equal(failureTitle('audio_interrupted'), 'audioInterrupted');
  assert.equal(failureTitle(new Error('private')), 'actionFailed');
});
