// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Delivery, Part, Pending, PendingFile, Upload } from '../../../bridge/types';

type StagedPart = {
  kind: 'staged';
  file?: PendingFile;
  upload?: Upload;
};
export type DisplayPart = Part | StagedPart;
export type PendingRow = {
  id: string;
  replyTo: string | null;
  delivery: Delivery;
  parts: DisplayPart[];
};

export function outboxRows(pending: readonly Pending[], uploads: readonly Upload[]) {
  // The same attachment ID may occur in two messages. Ignore progress that
  // outlived its pending part, including the last tick after a successful upload.
  const progress = new Map(
    uploads.map((upload) => [`${upload.message}/${upload.attachment}`, upload]),
  );
  const transfers: { file?: PendingFile; upload: Upload }[] = [];
  const rows: PendingRow[] = pending.map(({ message, delivery, staged_files }) => {
    const id = message.local_message_id;
    const { text, attachments } = message.content;
    const parts: DisplayPart[] = text ? [{ kind: 'text', text }] : [];
    for (const item of attachments) {
      if (item.state === 'uploaded') {
        parts.push({ kind: 'blob', blob: item.blob });
        continue;
      }
      const file = staged_files[item.attachment_id];
      const upload = progress.get(`${id}/${item.attachment_id}`);
      parts.push({ kind: 'staged', file, upload });
      if (upload) transfers.push({ file, upload });
    }
    return { id, replyTo: message.reply_to, delivery: delivery.state, parts };
  });
  return { rows, transfers };
}
