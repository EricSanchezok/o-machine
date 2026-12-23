// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { requireNativeView } from 'expo';
import { createContext } from 'react';
import type { NativeSyntheticEvent, ViewProps } from 'react-native';

// A pairing scopes mounted views. Network changes renew the session generation.
// Only this generation may start new work, even if the picture is still visible.
export type PhotoSession = { pairing: string; generation: string; allowAutomatic: boolean };
export const PhotoSessionContext = createContext<PhotoSession | undefined>(undefined);

export type PhotoIdentity = {
  generation: string;
  kind: 'local' | 'blob';
  id: string;
};

export type Photo = PhotoIdentity & { name: string; mime: string };

// Rendering, network permission and request identity are independent.
// displayPairing scopes visible derivatives inside the viewer only. It cannot
// authorize a read. All loaders require the live generation.
type DisplayRequest = { requestId: string; displayPairing?: string };
export type ThumbnailPolicy = 'cacheOnly' | 'derived' | 'allowOriginal';
export type ThumbnailRequest = PhotoIdentity &
  DisplayRequest & {
    rendition: 'thumbnail';
    fit: 'cover' | 'contain';
    thumbnailPolicy: ThumbnailPolicy;
  };
export type LargePhotoRequest = Photo &
  DisplayRequest & {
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
