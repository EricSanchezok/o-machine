// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type {
  LargePhotoRequest,
  Photo,
  PhotoLoad,
  PhotoSource,
  ThumbnailRequest,
} from '../bridge/photo';
import type { Extent } from './photoGeometry';

type Page = {
  key: string;
  index: number;
  thumbnail: ThumbnailRequest;
  thumbnailSize?: Extent;
  viewer?: LargePhotoRequest;
  viewerSize?: Extent;
  original?: LargePhotoRequest;
  originalSize?: Extent;
  revision: number;
};

export function hasSize(size?: Extent): size is Extent {
  return !!size && size.width > 0 && size.height > 0;
}

// Neighbors are cache-only. A selected photo beyond the visible grid can
// fetch its derivative after a miss, without triggering an original download.
function thumbnailAccess(page: Page, active: boolean): Page {
  const { thumbnail, thumbnailSize, viewerSize } = page;
  const missing = !!thumbnailSize && !hasSize(thumbnailSize);
  const needsDerivative =
    active &&
    thumbnail.kind === 'blob' &&
    !hasSize(viewerSize) &&
    (missing || thumbnail.thumbnailPolicy === 'derived');
  const thumbnailPolicy = needsDerivative ? 'derived' : 'cacheOnly';
  if (thumbnail.thumbnailPolicy === thumbnailPolicy) return page;
  const revision = page.revision + 1;
  return {
    ...page,
    revision,
    thumbnail: { ...thumbnail, thumbnailPolicy, requestId: String(revision) },
  };
}

function requestLarge(page: Page, photo: Photo, rendition: LargePhotoRequest['rendition']): Page {
  const revision = page.revision + 1;
  const request: LargePhotoRequest = {
    ...photo,
    rendition,
    fit: 'contain',
    requestId: String(revision),
  };
  return rendition === 'viewer'
    ? { ...page, revision, viewer: request, viewerSize: undefined }
    : { ...page, revision, original: request, originalSize: undefined };
}

// Keep at most five thumbnails, two completed neighbors and the selected viewer.
export function photoPages(photos: Photo[], index: number, previous: Page[] = []): Page[] {
  const first = Math.max(0, Math.min(index - 2, photos.length - 5));
  const pages = photos.slice(first, first + 5).map((photo, offset) => {
    const position = first + offset;
    const { generation, kind, id } = photo;
    const key = JSON.stringify([generation, kind, id, position]);
    const cached = previous.find((page) => page.key === key);
    const active = position === index;
    const page = thumbnailAccess(
      cached ?? {
        key,
        index: position,
        revision: 0,
        thumbnail: {
          generation,
          kind,
          id,
          rendition: 'thumbnail',
          thumbnailPolicy: 'cacheOnly',
          fit: 'contain',
          requestId: '0',
        },
      },
      active,
    );
    if (active) return page.viewer ? page : requestLarge(page, photo, 'viewer');
    if (page.viewer && (!hasSize(page.viewerSize) || Math.abs(position - index) > 1)) {
      return {
        ...page,
        viewer: undefined,
        viewerSize: undefined,
        original: undefined,
        originalSize: undefined,
      };
    }
    return page.original ? { ...page, original: undefined, originalSize: undefined } : page;
  });
  return pages.length === previous.length && pages.every((page, i) => page === previous[i])
    ? previous
    : pages;
}

// Retry the exact failed read. A concurrent thumbnail completion can replace
// the page, but a later viewer request must never be restarted by an old tap.
export function retryViewer(pages: Page[], failed: LargePhotoRequest): Page[] {
  const position = pages.findIndex((page) => page.viewer === failed);
  if (position < 0) return pages;
  const page = pages[position];
  if (!page.viewerSize || hasSize(page.viewerSize)) return pages;
  const next = pages.slice();
  next[position] = requestLarge(page, failed, 'viewer');
  return next;
}

export function requestOriginal(pages: Page[], viewer: LargePhotoRequest): Page[] {
  const position = pages.findIndex((page) => page.viewer === viewer);
  if (position < 0 || !hasSize(pages[position].viewerSize)) return pages;
  const next = pages.slice();
  next[position] = requestLarge(pages[position], viewer, 'original');
  return next;
}

export function loadedPage(pages: Page[], source: PhotoSource, size: PhotoLoad): Page[] {
  if (size.requestId !== source.requestId) return pages;
  const slot = source.rendition;
  const position = pages.findIndex((page) => page[slot] === source);
  if (position < 0) return pages;
  const field = `${slot}Size` as const;
  const previous = pages[position][field];
  if (previous?.width === size.width && previous.height === size.height) return pages;
  const next = pages.slice();
  next[position] = { ...pages[position], [field]: { width: size.width, height: size.height } };
  return next;
}
