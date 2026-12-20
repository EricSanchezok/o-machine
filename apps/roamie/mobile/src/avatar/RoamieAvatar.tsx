// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { BotAvatar } from '@luce-ui/bot-avatar';
import { View } from 'react-native';
import { useTheme } from '../design/Theme';

export type Presence = 'idle' | 'waiting' | 'transcribing' | 'listening' | 'speaking';

interface AvatarProps {
  state?: Presence;
  level?: number;
  visible: boolean;
  size?: number;
}

// Luce owns the motion. Waiting for a server turn stays visually quiet.
export function RoamieAvatar({ state = 'idle', level = 0, visible, size = 52 }: AvatarProps) {
  const { reduceMotion, dark } = useTheme();
  const active = visible && !reduceMotion;
  return (
    <View
      accessible={false}
      accessibilityElementsHidden
      importantForAccessibility="no-hide-descendants"
      style={{
        width: size,
        height: size,
        justifyContent: 'center',
        alignItems: 'center',
      }}
    >
      <BotAvatar
        shape="sphere"
        color={dark ? '#F4F6F5' : '#08090A'}
        eyeColor={dark ? '#101313' : '#FFFFFF'}
        eyes="pill"
        material="matte"
        size={size * 1.39}
        state={state === 'waiting' || state === 'transcribing' ? 'idle' : state}
        level={active && Number.isFinite(level) ? Math.max(0, Math.min(1, level)) : 0}
        colorScheme={dark ? 'dark' : 'light'}
        motion="none"
        shadow={false}
        paused={!active}
      />
    </View>
  );
}
