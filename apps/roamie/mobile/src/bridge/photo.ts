// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { requireNativeView } from 'expo';
import type { NativeSyntheticEvent, ViewProps } from 'react-native';

export type PhotoSource = {
  generation: string;
  kind: 'local' | 'blob';
  id: string;
};

export const PhotoThumbnail = requireNativeView<
  ViewProps & {
    source: PhotoSource;
    onThumbnail: (event: NativeSyntheticEvent<{ width: number; height: number }>) => void;
  }
>('RoamieCoreBridge');
