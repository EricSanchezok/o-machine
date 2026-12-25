// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { BlobInfo } from '../../../bridge/types';
import { fileKind } from '../../../media/fileType';
import type { DisplayPart } from './outbox';

const initialPartLimit = 12;

// A floating jump button can cover the last reading or intercept a slider.
// Keep it in the app bar while the reader can see an interactive answer.
export function visibleAnswer(
  visible: ReadonlySet<string>,
  key: string,
  parts: readonly DisplayPart[],
) {
  return visible.has(key) && parts.some((part) => part.kind === 'presentation');
}

// An event identifies its parts by position. Keep that position through
// caption layout and expansion, including two references to the same blob.
export function messageParts(parts: readonly DisplayPart[], user: boolean, expanded: boolean) {
  const indexed = parts.map((part, position) => ({ part, key: `${part.kind}/${position}` }));
  const ordered =
    user && indexed.length > 1
      ? [
          ...indexed.filter(({ part }) => part.kind !== 'text' && part.kind !== 'presentation'),
          ...indexed.filter(({ part }) => part.kind === 'text'),
          ...indexed.filter(({ part }) => part.kind === 'presentation'),
        ]
      : indexed;
  const shown = expanded ? ordered : ordered.slice(0, initialPartLimit);
  const photos: BlobInfo[] = [];
  const visible = shown.map(({ key, part }) => {
    if (part.kind !== 'blob' || fileKind(part.blob.mime) !== 'image')
      return { key, part, photo: undefined };
    const photo = { id: part.blob.blob_id, index: photos.length };
    photos.push(part.blob);
    return { key, part, photo };
  });
  return { visible, photos };
}
