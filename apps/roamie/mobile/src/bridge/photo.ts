// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { requireNativeView } from 'expo';
import type { NativeSyntheticEvent, ViewProps } from 'react-native';

import type { BlobInfo } from './types';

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

export type ThumbnailRequest = PhotoIdentity & {
  requestId: string;
  purpose?: 'timeline' | 'library';
};
export type GallerySource = PhotoIdentity & {
  purpose: 'gallery' | 'selected';
  requestId: string;
};
export type PhotoSource =
  | (PhotoIdentity & { purpose?: never })
  | ThumbnailRequest
  | GallerySource
  | (Photo & { purpose: 'viewer' | 'original' });

export type PhotoLoad = { width: number; height: number; requestId: string };

export const NativePhoto = requireNativeView<
  ViewProps & {
    source: PhotoSource;
    onPhotoLoad?: (event: NativeSyntheticEvent<PhotoLoad>) => void;
  }
>('RoamieCoreBridge');
