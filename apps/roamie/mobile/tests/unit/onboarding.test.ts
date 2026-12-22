// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import { settlePairingPreview } from '../../src/features/onboarding/pairing';

test('consumes pairing links before native resolution can remount the navigator', async () => {
  const order: string[] = [];
  let linkActive = true;
  let pendingCleared = false;
  let resolveNative!: () => void;
  const nativeCall = new Promise<void>((resolve) => {
    resolveNative = resolve;
  });

  const settling = settlePairingPreview({ id: 'preview-1', fromLink: true }, true, {
    clearPending: () => {
      pendingCleared = true;
      order.push('clearPending');
    },
    consumeLink: () => {
      assert.equal(pendingCleared, true);
      linkActive = false;
      order.push('consumeLink');
    },
    resolvePairing: async (id, accept) => {
      assert.equal(id, 'preview-1');
      assert.equal(accept, true);
      // Simulates RuntimeHost.redeem emitting "changed" and remounting RootNavigator
      // before resolvePairing returns: the link entry must already be consumed.
      assert.equal(linkActive, false);
      order.push('resolvePairing:start');
      await nativeCall;
      order.push('resolvePairing:end');
    },
    paired: () => {
      order.push('paired');
    },
  });

  assert.deepEqual(order, ['clearPending', 'consumeLink', 'resolvePairing:start']);
  resolveNative();
  await settling;
  assert.deepEqual(order, [
    'clearPending',
    'consumeLink',
    'resolvePairing:start',
    'resolvePairing:end',
    'paired',
  ]);
});

test('consumes pairing links even when declined or rejected without calling paired', async () => {
  const declined: string[] = [];
  await settlePairingPreview({ id: 'preview-2', fromLink: true }, false, {
    clearPending: () => declined.push('clearPending'),
    consumeLink: () => declined.push('consumeLink'),
    resolvePairing: async (id, accept) => {
      declined.push(`resolve:${id}:${accept}`);
    },
    paired: () => declined.push('paired'),
  });
  assert.deepEqual(declined, ['clearPending', 'consumeLink', 'resolve:preview-2:false']);

  const failed: string[] = [];
  await assert.rejects(
    settlePairingPreview({ id: 'preview-3', fromLink: true }, true, {
      clearPending: () => failed.push('clearPending'),
      consumeLink: () => failed.push('consumeLink'),
      resolvePairing: async () => {
        failed.push('resolve:fail');
        throw { code: 'ERR_PAIRING_TICKET_EXPIRED' };
      },
      paired: () => failed.push('paired'),
    }),
  );
  assert.deepEqual(failed, ['clearPending', 'consumeLink', 'resolve:fail']);
});

test('leaves link state untouched when resolving a scanned or pasted pairing preview', async () => {
  const order: string[] = [];
  await settlePairingPreview({ id: 'preview-4', fromLink: false }, true, {
    clearPending: () => order.push('clearPending'),
    consumeLink: () => order.push('consumeLink'),
    resolvePairing: async () => {
      order.push('resolvePairing');
    },
    paired: () => order.push('paired'),
  });
  assert.deepEqual(order, ['clearPending', 'resolvePairing', 'paired']);
});
