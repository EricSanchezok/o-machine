// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AttachmentCategory, LibraryItem } from '../../bridge/types';
import { fileTypeLabel } from '../../i18n/locale';

export const filters = [
  [null, 'libraryAll'],
  ['photo', 'libraryPhotos'],
  ['document', 'libraryDocuments'],
  ['other', 'libraryOther'],
] as const;

export function entryKey({ position }: LibraryItem) {
  return [position.event_id, position.part_index].join('/');
}

export function columnsFor(category: AttachmentCategory | null, width: number, fontScale: number) {
  if (category === 'photo') return width < 275 ? 2 : 3;
  if (category || width / Math.max(1, fontScale) < 290) return 1;
  return 2;
}

export function isPhoto(item: LibraryItem) {
  return fileTypeLabel(item.blob.mime) === 'fileImage';
}

export function fileCaption(item: LibraryItem) {
  const label = item.blob.name?.split(/[\\/]/).pop()?.trim();
  const suffix = label?.includes('.') ? label.split('.').pop() : undefined;
  if (!suffix || !/^[a-z0-9]{1,7}$/i.test(suffix)) return { label };
  return { label, extension: suffix.toUpperCase() };
}
