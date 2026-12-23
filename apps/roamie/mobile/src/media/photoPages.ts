// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Photo } from '../bridge/photo';
import type { Extent } from './photoGeometry';

type GallerySource = Pick<Photo, 'generation' | 'kind' | 'id'> & { purpose: 'gallery' };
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

// Keep the strip's five cache reads mounted. Only a deliberate selection
// starts a viewer read. Retain at most its two decoded, finished neighbors.
export function photoPages(photos: Photo[], index: number, previous: Page[] = []): Page[] {
  const first = Math.max(0, Math.min(index - 2, photos.length - 5));
  const pages = photos.slice(first, first + 5).map((photo, offset) => {
    const position = first + offset;
    const { generation, kind, id } = photo;
    const key = JSON.stringify([generation, kind, id, position]);
    const cached = previous.find((page) => page.key === key);
    const page: Page = cached ?? {
      key,
      index: position,
      gallery: { generation, kind, id, purpose: 'gallery' },
      attempt: 0,
    };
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
  size: Extent,
): Page[] {
  const position = pages.findIndex((page) => page[source.purpose] === source);
  if (position < 0) return pages;
  const field =
    source.purpose === 'gallery'
      ? 'preview'
      : source.purpose === 'viewer'
        ? 'image'
        : 'originalSize';
  const previous = pages[position][field];
  if (previous?.width === size.width && previous.height === size.height) return pages;
  const next = pages.slice();
  next[position] = { ...pages[position], [field]: { width: size.width, height: size.height } };
  return next;
}
