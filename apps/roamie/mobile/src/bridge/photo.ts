// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { requireNativeView } from 'expo';
import { createContext } from 'react';
import type { NativeSyntheticEvent, ViewProps } from 'react-native';

import type { BlobInfo } from './types';

// Only the active pairing may grant automatic thumbnail reads.
// Explicit viewer and file actions have their own bounded native requests.
export const AutomaticPhotoDownloads = createContext(false);

export type PhotoIdentity = {
  generation: string;
  kind: 'local' | 'blob';
  id: string;
};

export type Photo = PhotoIdentity & { name: string; mime: string };
export function blobPhoto(generation: string, blob: BlobInfo, fallback: string): Photo {
  return {
    generation,
    kind: 'blob',
    id: blob.blob_id,
    name: blob.name || fallback,
    mime: blob.mime,
  };
}

// Rendering, network permission and request identity are independent.
// Native thumbs may keep their bitmap as permission changes in the same session.
export type ThumbnailPolicy = 'cacheOnly' | 'derived' | 'allowOriginal';
export type ThumbnailRequest = PhotoIdentity & {
  requestId: string;
  rendition: 'thumbnail';
  fit: 'cover' | 'contain';
  thumbnailPolicy: ThumbnailPolicy;
};
export type LargePhotoRequest = Photo & {
  requestId: string;
  rendition: 'viewer' | 'original';
  fit: 'contain';
};
export type PhotoSource = ThumbnailRequest | LargePhotoRequest;

export function cachedThumbnail({ generation, kind, id }: PhotoIdentity): ThumbnailRequest {
  return {
    generation,
    kind,
    id,
    requestId: '0',
    rendition: 'thumbnail',
    fit: 'cover',
    thumbnailPolicy: 'cacheOnly',
  };
}
export type PhotoLoad = { width: number; height: number; requestId: string };

export const NativePhoto = requireNativeView<
  ViewProps & {
    source: PhotoSource;
    onPhotoLoad?: (event: NativeSyntheticEvent<PhotoLoad>) => void;
  }
>('RoamieCoreBridge');
