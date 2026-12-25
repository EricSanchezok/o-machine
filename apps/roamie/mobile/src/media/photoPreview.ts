// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type {
  Photo,
  PhotoIdentity,
  PhotoLoad,
  ThumbnailPolicy,
  ThumbnailRequest,
} from '../bridge/photo';
import type { BlobInfo } from '../bridge/types';
import type { translator } from '../i18n/locale';
import { fileDisplayName } from './fileType';

export function blobPhoto(
  generation: string,
  blob: BlobInfo,
  t: ReturnType<typeof translator>,
): Photo {
  return {
    generation,
    kind: 'blob',
    id: blob.blob_id,
    name: fileDisplayName(blob, t),
    mime: blob.mime,
  };
}

export function cachedThumbnail(
  { generation, kind, id }: PhotoIdentity,
  requestId = '0',
): ThumbnailRequest {
  return {
    generation,
    kind,
    id,
    requestId,
    rendition: 'thumbnail',
    fit: 'cover',
    thumbnailPolicy: 'cacheOnly',
  };
}

type Preview = { source: ThumbnailRequest; ratio?: number };
type PreviewChange = (current: Preview) => Preview;

// Expo receives a string map on both platforms.
function nextRequestId(previous?: ThumbnailRequest) {
  return String(Number(previous?.requestId ?? 0) + 1);
}

// Each binding belongs to one mounted tile. A result can already be queued
// on the JS thread by the time the native view cancels the previous read.
export function bindPreview(
  photo: PhotoIdentity,
  allowDownload: boolean,
  previous?: Preview,
): Preview {
  const { generation, kind, id } = photo;
  const source = previous?.source;
  const samePhoto = source?.generation === generation && source.kind === kind && source.id === id;
  if (previous && samePhoto && (allowDownload || source.thumbnailPolicy === 'cacheOnly'))
    return previous;
  return {
    source: cachedThumbnail(photo, nextRequestId(source)),
    ratio: samePhoto && previous?.ratio ? previous.ratio : undefined,
  };
}

// Start the dwell time on the mounted photo, independent of the virtualized
// list's changing row indices. Cache hits and rows without photos need no fetch.
export function schedulePhotoDownload(
  source: ThumbnailRequest,
  update: (change: PreviewChange) => void,
  thumbnailPolicy: Exclude<ThumbnailPolicy, 'cacheOnly'> = 'allowOriginal',
) {
  const timer = setTimeout(() => {
    update((current) => {
      if (current.source !== source || current.ratio) return current;
      return { source: { ...source, thumbnailPolicy, requestId: nextRequestId(source) } };
    });
  }, 200);
  return () => clearTimeout(timer);
}

export function loadedPreview(current: Preview, result: PhotoLoad): Preview {
  if (result.requestId !== current.source.requestId) return current;
  const ratio = result.width > 0 && result.height > 0 ? result.width / result.height : 0;
  return current.ratio === ratio ? current : { source: current.source, ratio };
}
