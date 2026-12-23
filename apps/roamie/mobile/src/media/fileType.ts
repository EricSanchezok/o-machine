// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Match AttachmentCategory::from_mime for photo membership. A photo can
// be present in history even when no static rendition is available.
export function fileKind(mime: string) {
  const type = mime.split(';', 1)[0].trim().toLowerCase();
  const slash = type.indexOf('/');
  if (slash < 1 || slash === type.length - 1 || type.slice(slash + 1) === '*') return 'other';
  if (type === 'application/pdf') return 'pdf';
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
  image: 'fileImage',
  text: 'fileText',
  video: 'fileVideo',
  audio: 'fileAudio',
  other: 'fileOther',
} as const;

export function fileTypeLabel(mime: string) {
  return labels[fileKind(mime)];
}
