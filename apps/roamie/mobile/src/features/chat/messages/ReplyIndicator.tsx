// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useEffect } from 'react';
import { View } from 'react-native';
import Animated, {
  cancelAnimation,
  Easing,
  type SharedValue,
  useAnimatedStyle,
  useSharedValue,
  withRepeat,
  withTiming,
} from 'react-native-reanimated';
import { Action } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import { motion, radius, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';

function Dot({ phase, delay }: { phase: SharedValue<number>; delay: number }) {
  const { colors } = useTheme();
  const pulse = useAnimatedStyle(() => {
    const amplitude =
      phase.value < 0 ? 0.7 : Math.max(0, Math.sin((phase.value - delay) * Math.PI * 2));
    return {
      opacity: 0.38 + 0.62 * amplitude,
      transform: [{ translateY: -space.hair * amplitude }],
    };
  });
  return (
    <Animated.View
      style={[
        {
          width: space.snug,
          height: space.snug,
          borderRadius: radius.round,
          backgroundColor: colors.secondary,
        },
        pulse,
      ]}
    />
  );
}

export function ReplyIndicator({
  state,
  open,
}: {
  state: 'working' | 'paused' | 'failed';
  open: () => void;
}) {
  const { colors, reduceMotion } = useTheme();
  const { t } = useLanguage();
  const failed = state === 'failed';
  const phase = useSharedValue(-1);
  useEffect(() => {
    if (state !== 'working' || reduceMotion) {
      phase.value = -1;
      return;
    }
    phase.value = 0;
    phase.value = withRepeat(withTiming(1, { duration: motion.pulse, easing: Easing.linear }), -1);
    return () => cancelAnimation(phase);
  }, [state, phase, reduceMotion]);
  return (
    <Action
      testID={failed ? 'reply-failed' : 'reply-progress'}
      style={{ alignSelf: 'flex-start' }}
      label={t(failed ? 'replyFailed' : 'preparingReply')}
      accessibilityHint={t('replyProgress')}
      onPress={open}
    >
      {failed ? (
        <Text tone="danger" variant="detail">
          {t('replyFailed')}
        </Text>
      ) : (
        <View
          style={{
            flexDirection: 'row',
            gap: space.tiny,
            paddingHorizontal: space.regular,
            paddingVertical: space.inset,
            backgroundColor: colors.incoming,
            borderRadius: radius.message,
          }}
        >
          <Dot phase={phase} delay={0} />
          <Dot phase={phase} delay={0.13} />
          <Dot phase={phase} delay={0.26} />
        </View>
      )}
    </Action>
  );
}
