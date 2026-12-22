// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { StyleSheet, View } from 'react-native';
import Svg, { Defs, LinearGradient, Rect, Stop } from 'react-native-svg';
import { useTheme } from '../Theme';

// A quiet edge behind floating controls. Let the list keep all its hit targets.
export function EdgeFade({ edge, height }: { edge: 'top' | 'bottom'; height: number }) {
  const { colors } = useTheme();
  const top = edge === 'top';
  return (
    <View
      pointerEvents="none"
      style={[
        StyleSheet.absoluteFill,
        { height, top: top ? 0 : undefined, bottom: top ? undefined : 0 },
      ]}
    >
      <Svg width="100%" height="100%">
        <Defs>
          <LinearGradient
            id="edge"
            x1="0%"
            x2="0%"
            y1={top ? '0%' : '100%'}
            y2={top ? '100%' : '0%'}
          >
            <Stop offset="0%" stopColor={colors.canvas} stopOpacity={1} />
            <Stop offset="50%" stopColor={colors.canvas} stopOpacity={0.85} />
            <Stop offset="100%" stopColor={colors.canvas} stopOpacity={0} />
          </LinearGradient>
        </Defs>
        <Rect x="0" y="0" width="100%" height="100%" fill="url(#edge)" />
      </Svg>
    </View>
  );
}
