// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type {
  LargePhotoRequest,
  Photo,
  PhotoLoad,
  PhotoSession,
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
  const { generation, kind, id, mime, name } = photo;
  const { displayPairing } = page.thumbnail;
  const request: LargePhotoRequest = {
    generation,
    kind,
    id,
    mime,
    name,
    ...(rendition === 'viewer' && displayPairing ? { displayPairing } : {}),
    rendition,
    fit: 'contain',
    requestId: String(revision),
  };
  return rendition === 'viewer'
    ? { ...page, revision, viewer: request, viewerSize: undefined }
    : { ...page, revision, original: request, originalSize: undefined };
}

// A mounted page has two lifetimes. Only a confirmed blob can stay visible
// through a path change on the same pairing. Give every read a fresh identity.
function bindPage(
  previous: Page[],
  photo: Photo,
  index: number,
  active: boolean,
  session?: Pick<PhotoSession, 'generation' | 'pairing'>,
): Page {
  const { generation, kind, id } = photo;
  const displayPairing =
    kind === 'blob' && session?.generation === generation ? session.pairing : undefined;
  const owner = displayPairing ? `pairing:${displayPairing}` : `session:${generation}`;
  const key = JSON.stringify([owner, kind, id, index]);
  const mounted = previous.find((page) => page.key === key);
  if (mounted?.thumbnail.generation === generation) return mounted;

  const revision = mounted ? mounted.revision + 1 : 0;
  const thumbnail: ThumbnailRequest = {
    generation,
    kind,
    id,
    ...(displayPairing ? { displayPairing } : {}),
    rendition: 'thumbnail',
    thumbnailPolicy: 'cacheOnly',
    fit: 'contain',
    requestId: String(revision),
  };
  const page: Page = { key, index, revision, thumbnail };
  if (hasSize(mounted?.thumbnailSize)) page.thumbnailSize = mounted.thumbnailSize;
  if (!active || !hasSize(mounted?.viewerSize)) return page;
  return { ...requestLarge(page, photo, 'viewer'), viewerSize: mounted.viewerSize };
}

// Keep at most five thumbnails, two completed neighbors and the selected viewer.
export function photoPages(
  photos: Photo[],
  index: number,
  previous: Page[] = [],
  session?: Pick<PhotoSession, 'generation' | 'pairing'>,
): Page[] {
  const first = Math.max(0, Math.min(index - 2, photos.length - 5));
  const pages = photos.slice(first, first + 5).map((photo, offset) => {
    const position = first + offset;
    const active = position === index;
    const page = thumbnailAccess(bindPage(previous, photo, position, active, session), active);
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

export type StripPhoto = { key: string; index: number; source?: ThumbnailRequest };

// The filmstrip shares the mounted pages. It never upgrades a cache miss.
export function stripThumbnails(pages: Page[]): StripPhoto[] {
  return pages.map(({ key, index, thumbnail, thumbnailSize }) => ({
    key,
    index,
    source: hasSize(thumbnailSize)
      ? { ...thumbnail, fit: 'cover', thumbnailPolicy: 'cacheOnly' }
      : undefined,
  }));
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
