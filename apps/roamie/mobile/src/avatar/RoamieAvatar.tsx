// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { BotAvatar } from '@luce-ui/bot-avatar';
import { useEffect, useState } from 'react';
import { View } from 'react-native';
import { useTheme } from '../design/Theme';
import { useLanguage } from '../i18n/Language';

export type Presence = 'idle' | 'waiting' | 'transcribing' | 'listening' | 'speaking';

interface AvatarProps {
  state?: Presence;
  level?: number;
  visible: boolean;
  size?: number;
}

const idleMotionMs = 8_000;

export function RoamieAvatar({ state = 'idle', level = 0, visible, size = 52 }: AvatarProps) {
  const { colors, reduceMotion, dark } = useTheme();
  const { t } = useLanguage();
  const expression = state === 'listening' || state === 'speaking' ? state : 'idle';
  const [settled, setSettled] = useState(false);
  const idle = expression === 'idle';
  useEffect(() => {
    if (!visible || reduceMotion || !idle) return;
    setSettled(false);
    const timer = setTimeout(() => setSettled(true), idleMotionMs);
    return () => clearTimeout(timer);
  }, [idle, reduceMotion, visible]);
  // A fresh, paused Luce frame has open eyes. Pausing in place can freeze a blink.
  const still = reduceMotion || (idle && settled);
  const active = visible && !still;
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
        key={still ? 'rest' : 'live'}
        accessibilityLabel={t(state)}
        shape="sphere"
        color={colors.sphere}
        eyeColor={colors.eyes}
        eyes="pill"
        material="matte"
        size={size * 1.39}
        state={reduceMotion ? 'idle' : expression}
        level={active && Number.isFinite(level) ? Math.max(0, Math.min(1, level)) : 0}
        colorScheme={dark ? 'dark' : 'light'}
        motion="none"
        shadow={false}
        paused={!active}
      />
    </View>
  );
}
