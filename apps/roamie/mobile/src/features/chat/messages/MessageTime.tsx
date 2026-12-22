// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { ReactNode } from 'react';
import Animated, { type SharedValue, useAnimatedStyle } from 'react-native-reanimated';
import { Text } from '../../../design/primitives/Text';
import { space } from '../../../design/tokens';
import { timeRevealDistance } from './replyGesture';

// Move quotes and pending content with the rest of the row. In a multipart
// message, each visible part aligns its own label with the same event time.
export function TimestampRow({
  offset,
  children,
}: {
  offset: SharedValue<number>;
  children: ReactNode;
}) {
  const shift = useAnimatedStyle(() => ({ transform: [{ translateX: -offset.value }] }));
  return <Animated.View style={shift}>{children}</Animated.View>;
}

export function MessageTime({ offset, time }: { offset: SharedValue<number>; time: string }) {
  const reveal = useAnimatedStyle(() => ({
    opacity: Math.min(1, offset.value / (timeRevealDistance * 0.8)),
  }));
  return (
    <Animated.View
      pointerEvents="none"
      importantForAccessibility="no-hide-descendants"
      accessibilityElementsHidden
      style={[
        {
          position: 'absolute',
          right: -timeRevealDistance,
          top: 0,
          bottom: 0,
          width: timeRevealDistance,
          paddingLeft: space.tiny,
          justifyContent: 'center',
          alignItems: 'flex-end',
        },
        reveal,
      ]}
    >
      <Text tone="secondary" variant="time" numberOfLines={1} adjustsFontSizeToFit>
        {time}
      </Text>
    </Animated.View>
  );
}
