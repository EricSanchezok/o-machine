// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { Pending, Upload } from '../../src/bridge/types';
import { outboxRows } from '../../src/features/chat/timeline/outbox';

const attachment = '340282366920938463463374607431768211455';
const first = '9007199254740992';
const second = '9007199254740993';

function queued(message: string, name: string): Pending {
  return {
    delivery: { state: 'queued' },
    staged_files: { [attachment]: { name, mime: 'text/plain', size_bytes: 100 } },
    message: {
      local_message_id: message,
      reply_to: '44',
      content: {
        text: 'Check these files',
        attachments: [{ state: 'staged', attachment_id: attachment }],
      },
    },
  };
}

const uploading: Upload = { message: first, attachment, bytes: 81, total: 100, error: null };
const failed: Upload = {
  message: second,
  attachment,
  bytes: 0,
  total: 0,
  error: 'invalid_attachment',
};

test('transfer names, order and retries stay scoped to both message and attachment', () => {
  const messages = [queued(first, 'itinerary.txt'), queued(second, 'tickets.txt')];
  const { rows, transfers } = outboxRows(messages, [failed, uploading]);
  assert.deepEqual(
    transfers.map(({ file, upload }) => [
      file?.name,
      upload.message,
      upload.attachment,
      upload.error,
    ]),
    [
      ['itinerary.txt', first, attachment, null],
      ['tickets.txt', second, attachment, 'invalid_attachment'],
    ],
  );
  assert.equal(rows[0].replyTo, '44');
  assert.deepEqual(rows[1].parts, [
    { kind: 'text', text: 'Check these files' },
    { kind: 'staged', file: messages[1].staged_files[attachment], upload: failed },
  ]);
});

test('late ticks for retired uploads cannot restore a retry after attachment verification', () => {
  const message = queued(first, 'verified.txt');
  const blob = { blob_id: 'blob', mime: 'text/plain', name: 'verified.txt' };
  message.message.content.attachments[0] = { state: 'uploaded', blob };
  const { rows, transfers } = outboxRows([message], [uploading, failed]);
  assert.equal(transfers.length, 0);
  assert.deepEqual(rows[0].parts.at(-1), { kind: 'blob', blob });
});

test('an offline attachment and a failed sibling keep their own metadata and retry action', () => {
  const queuedPair = queued(second, 'original.txt');
  queuedPair.message.content.attachments.push({ state: 'staged', attachment_id: '2' });
  const secondPart = { ...failed, attachment: '2' };
  const { rows, transfers } = outboxRows([queuedPair], [secondPart]);
  assert.deepEqual(rows[0].parts.slice(1), [
    { kind: 'staged', file: queuedPair.staged_files[attachment], upload: undefined },
    { kind: 'staged', file: undefined, upload: secondPart },
  ]);
  assert.deepEqual(transfers, [{ file: undefined, upload: secondPart }]);
});
