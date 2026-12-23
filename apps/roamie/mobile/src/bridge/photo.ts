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

export type PhotoSource =
  (PhotoIdentity & { purpose?: 'gallery' | 'timeline' }) | (Photo & { purpose: 'viewer' });

export const NativePhoto = requireNativeView<
  ViewProps & {
    source: PhotoSource;
    onPhotoLoad?: (event: NativeSyntheticEvent<{ width: number; height: number }>) => void;
  }
>('RoamieCoreBridge');
