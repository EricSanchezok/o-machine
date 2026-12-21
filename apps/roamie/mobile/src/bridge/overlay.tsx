// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { requireNativeView } from 'expo';
import { Platform, View, type ViewProps } from 'react-native';

type SurfaceProps = Pick<ViewProps, 'style' | 'children' | 'accessibilityViewIsModal'> & {
  covered: boolean;
};

export const OverlaySurface =
  Platform.OS === 'android'
    ? requireNativeView<SurfaceProps>('RoamieCoreBridge', 'OverlaySurface')
    : function OverlaySurface({ covered, ...props }: SurfaceProps) {
        return (
          <View
            {...props}
            collapsable={false}
            accessibilityElementsHidden={covered}
            pointerEvents={covered ? 'none' : 'auto'}
          />
        );
      };
