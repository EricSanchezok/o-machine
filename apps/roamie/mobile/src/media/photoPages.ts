// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { GallerySource, Photo } from '../bridge/photo';
import type { Extent } from './photoGeometry';

type ViewerSource = Photo & { purpose: 'viewer' };
type OriginalSource = Photo & { purpose: 'original' };
type Page = {
  key: string;
  index: number;
  gallery: GallerySource;
  viewer?: ViewerSource;
  original?: OriginalSource;
  originalSize?: Extent;
  preview?: Extent;
  image?: Extent;
  attempt: number;
};

export function hasSize(size?: Extent): size is Extent {
  return !!size && size.width > 0 && size.height > 0;
}

// A selection beyond the visible grid may have no cached image at all.
// Only that page can request a thumbnail while its larger preview streams.
// Revoke permission immediately on a page turn without unmounting the bitmap.
function galleryBinding(page: Page, active: boolean): Page {
  const { gallery, preview, image } = page;
  const missing = preview !== undefined && !hasSize(preview);
  const selected =
    active &&
    gallery.kind === 'blob' &&
    !hasSize(image) &&
    (missing || gallery.purpose === 'selected');
  const purpose = selected ? 'selected' : 'gallery';
  if (gallery.purpose === purpose) return page;
  return {
    ...page,
    gallery: { ...gallery, purpose, requestId: String(Number(gallery.requestId) + 1) },
  };
}

// Keep at most five thumbnails, two completed neighbors and the selected viewer.
export function photoPages(photos: Photo[], index: number, previous: Page[] = []): Page[] {
  const first = Math.max(0, Math.min(index - 2, photos.length - 5));
  const pages = photos.slice(first, first + 5).map((photo, offset) => {
    const position = first + offset;
    const { generation, kind, id } = photo;
    const key = JSON.stringify([generation, kind, id, position]);
    const cached = previous.find((page) => page.key === key);
    const page = galleryBinding(
      cached ?? {
        key,
        index: position,
        gallery: { generation, kind, id, purpose: 'gallery', requestId: '0' },
        attempt: 0,
      },
      position === index,
    );
    if (position === index && !page.viewer) {
      return {
        ...page,
        viewer: { ...photo, purpose: 'viewer' as const },
        attempt: page.attempt + 1,
      };
    }
    if (
      position !== index &&
      page.viewer &&
      (!hasSize(page.image) || Math.abs(position - index) > 1)
    ) {
      return {
        ...page,
        viewer: undefined,
        image: undefined,
        original: undefined,
        originalSize: undefined,
      };
    }
    if (position !== index && page.original) {
      return { ...page, original: undefined, originalSize: undefined };
    }
    return page;
  });
  return pages.length === previous.length && pages.every((page, i) => page === previous[i])
    ? previous
    : pages;
}

// Only the active page may own an original. Leave the lower resolution
// surfaces in place throughout a download, an error and an explicit retry.
export function requestOriginal(pages: Page[], position: number, photo: Photo): Page[] {
  return pages.map((page) =>
    page.index === position
      ? { ...page, original: { ...photo, purpose: 'original' }, originalSize: undefined }
      : page,
  );
}

export function loadedPage(
  pages: Page[],
  source: GallerySource | ViewerSource | OriginalSource,
  size: Extent & { requestId?: string },
): Page[] {
  if ('requestId' in source && size.requestId !== undefined && size.requestId !== source.requestId)
    return pages;
  const slot = source.purpose === 'selected' ? 'gallery' : source.purpose;
  const position = pages.findIndex((page) => page[slot] === source);
  if (position < 0) return pages;
  const field = slot === 'gallery' ? 'preview' : slot === 'viewer' ? 'image' : 'originalSize';
  const previous = pages[position][field];
  if (previous?.width === size.width && previous.height === size.height) return pages;
  const next = pages.slice();
  next[position] = { ...pages[position], [field]: { width: size.width, height: size.height } };
  return next;
}
