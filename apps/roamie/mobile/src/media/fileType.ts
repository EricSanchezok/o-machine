// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { BlobInfo } from '../bridge/types';
import type { translator } from '../i18n/locale';

// Match AttachmentCategory::from_mime for photo membership. A photo can
// be present in history even when no static rendition is available.
export function fileKind(mime: string) {
  const type = mime.split(';', 1)[0].trim().toLowerCase();
  const slash = type.indexOf('/');
  if (slash < 1 || slash === type.length - 1 || type.slice(slash + 1) === '*') return 'other';
  switch (type) {
    case 'application/pdf':
      return 'pdf';
    case 'text/csv':
    case 'text/tab-separated-values':
    case 'application/vnd.ms-excel':
    case 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet':
    case 'application/vnd.oasis.opendocument.spreadsheet':
    case 'application/vnd.apple.numbers':
      return 'spreadsheet';
    case 'application/vnd.ms-powerpoint':
    case 'application/vnd.openxmlformats-officedocument.presentationml.presentation':
    case 'application/vnd.oasis.opendocument.presentation':
    case 'application/vnd.apple.keynote':
      return 'presentation';
    case 'application/msword':
    case 'application/vnd.openxmlformats-officedocument.wordprocessingml.document':
    case 'application/vnd.oasis.opendocument.text':
    case 'application/vnd.apple.pages':
    case 'application/rtf':
    case 'text/rtf':
    case 'application/epub+zip':
      return 'document';
    case 'application/json':
    case 'application/xml':
      return 'text';
    case 'application/zip':
    case 'application/gzip':
    case 'application/x-7z-compressed':
    case 'application/vnd.rar':
    case 'application/x-tar':
      return 'archive';
  }
  const family = type.slice(0, slash);
  switch (family) {
    case 'image':
    case 'text':
    case 'video':
    case 'audio':
      return family;
    default:
      return 'other';
  }
}

const labels = {
  pdf: 'filePdf',
  document: 'fileDocument',
  spreadsheet: 'fileSpreadsheet',
  presentation: 'filePresentation',
  archive: 'fileArchive',
  image: 'fileImage',
  text: 'fileText',
  video: 'fileVideo',
  audio: 'fileAudio',
  other: 'fileOther',
} as const;

export function fileTypeLabel(mime: string) {
  return labels[fileKind(mime)];
}

// Keep the original title separate from the type label and native export policy.
export function fileDisplayName({ name, mime }: BlobInfo, t: ReturnType<typeof translator>) {
  return name?.split(/[\\/]/).pop()?.trim() || t(fileTypeLabel(mime));
}
