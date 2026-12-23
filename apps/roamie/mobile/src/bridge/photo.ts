// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { requireNativeView } from 'expo';
import { createContext } from 'react';
import type { NativeSyntheticEvent, ViewProps } from 'react-native';

// Only this live session may authorize automatic photo reads. Explicit
// viewer and file actions use their own bounded native requests.
export const AutomaticPhotoSession = createContext<string | undefined>(undefined);

export type PhotoIdentity = {
  generation: string;
  kind: 'local' | 'blob';
  id: string;
};

export type Photo = PhotoIdentity & { name: string; mime: string };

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

export type PhotoLoad = { width: number; height: number; requestId: string };

export const NativePhoto = requireNativeView<
  ViewProps & {
    source: PhotoSource;
    onPhotoLoad?: (event: NativeSyntheticEvent<PhotoLoad>) => void;
  }
>('RoamieCoreBridge');
