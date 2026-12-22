// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronRight from 'lucide-react-native/icons/chevron-right';
import Lightbulb from 'lucide-react-native/icons/lightbulb';
import { useEffect } from 'react';
import { View } from 'react-native';
import Animated, {
  cancelAnimation,
  Easing,
  FadeIn,
  useAnimatedStyle,
  useSharedValue,
  withRepeat,
  withTiming,
} from 'react-native-reanimated';
import Svg, { Circle } from 'react-native-svg';
import { Action } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import { motion, size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { type BotProcess, processSummary } from '../timeline/botConversation';

const dots = Array.from({ length: 10 }, (_, index) => {
  const angle = (index * Math.PI) / 5;
  return { cx: 10 + 8 * Math.cos(angle), cy: 10 + 8 * Math.sin(angle), opacity: (index + 1) / 10 };
});

function WorkingIndicator() {
  const { colors, reduceMotion } = useTheme();
  const angle = useSharedValue(0);
  useEffect(() => {
    if (reduceMotion) return;
    angle.value = 0;
    angle.value = withRepeat(
      withTiming(360, { duration: motion.pulse, easing: Easing.linear }),
      -1,
    );
    return () => cancelAnimation(angle);
  }, [angle, reduceMotion]);
  const spin = useAnimatedStyle(() => ({ transform: [{ rotate: `${angle.value}deg` }] }));
  return (
    <Animated.View style={spin}>
      <Svg width={size.smallIcon} height={size.smallIcon} viewBox="0 0 20 20">
        {dots.map((dot) => (
          <Circle key={dot.opacity} {...dot} r={1.45} fill={colors.secondary} />
        ))}
      </Svg>
    </Animated.View>
  );
}

// Only summaries with inspectable steps act like buttons.
export function ProcessSummary({
  block,
  open,
  working,
}: {
  block?: BotProcess;
  open?: () => void;
  working?: boolean;
}) {
  const { t } = useLanguage();
  const { colors, reduceMotion } = useTheme();
  const { label, active, failures, expandable } = block
    ? processSummary(block, t)
    : { label: t('botWorking'), active: true, failures: 0, expandable: false };
  const failed = failures ? t('failedActions', { count: failures }) : undefined;
  const contents = (
    <View style={{ flexDirection: 'row', alignItems: 'center', gap: space.snug, flexShrink: 1 }}>
      {active || working ? (
        <WorkingIndicator />
      ) : (
        <Lightbulb size={size.smallIcon} color={colors.secondary} />
      )}
      <Animated.View
        key={label}
        entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}
        style={{ flexShrink: 1 }}
      >
        <Text variant="detail" numberOfLines={1} tone="secondary">
          {label}
        </Text>
      </Animated.View>
      {failed && (
        <Text variant="caption" tone="danger" style={{ flexShrink: 1 }}>
          {failed}
        </Text>
      )}
      {expandable && <ChevronRight size={size.smallIcon} color={colors.secondary} />}
    </View>
  );
  if (!expandable)
    return (
      <View accessible accessibilityLabel={label} style={{ paddingVertical: space.medium }}>
        {contents}
      </View>
    );
  return (
    <Action
      testID="bot-process"
      label={[label, failed].filter(Boolean).join(', ')}
      accessibilityHint={t('taskProgress')}
      style={{
        alignSelf: 'flex-start',
        maxWidth: '100%',
        paddingRight: space.snug,
      }}
      onPress={open}
    >
      {contents}
    </Action>
  );
}
