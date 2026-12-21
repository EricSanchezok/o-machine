// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import X from 'lucide-react-native/icons/x';
import { type ReactNode, useEffect } from 'react';
import {
  KeyboardAvoidingView,
  Platform,
  Pressable,
  ScrollView,
  StyleSheet,
  useWindowDimensions,
  View,
} from 'react-native';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';
import Animated, {
  Easing,
  useAnimatedStyle,
  useSharedValue,
  withTiming,
} from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { scheduleOnRN } from 'react-native-worklets';
import { useLanguage } from '../../i18n/Language';
import { useTheme } from '../Theme';
import { motion, radius, size, space } from '../tokens';
import { Action } from './Action';
import { useKeyboardLayout } from './keyboard';
import { Overlay } from './Overlay';
import { Text } from './Text';

export function Sheet({
  title,
  dismiss,
  children,
  side = false,
}: {
  title: string;
  dismiss?: () => void;
  children: ReactNode;
  side?: boolean;
}) {
  const { colors, reduceMotion } = useTheme();
  const { visible: keyboard, constrained } = useKeyboardLayout();
  const insets = useSafeAreaInsets();
  const { t } = useLanguage();
  const { width, height } = useWindowDimensions();
  const distance = useSharedValue(0);
  const travel = side ? Math.min(width * 0.86, 400) : height;
  // Animate relative to the live layout. A directory or preview can change
  // the sheet's height while it enters, before its safe-area padding settles.
  const extent = useSharedValue(travel);
  const entrance = useSharedValue(reduceMotion ? 1 : 0);
  useEffect(() => {
    entrance.value = reduceMotion
      ? 1
      : withTiming(1, { duration: motion.settle, easing: Easing.out(Easing.cubic) });
  }, [entrance, reduceMotion]);
  const canDismiss = !!dismiss;
  useEffect(() => {
    if (!canDismiss) distance.value = 0;
  }, [canDismiss, distance]);
  const drag = Gesture.Pan()
    .enabled(canDismiss)
    .minDistance(9)
    .onUpdate((event) => {
      distance.value = Math.max(0, side ? -event.translationX : event.translationY);
    })
    .onFinalize((event, success) => {
      const speed = side ? -event.velocityX : event.velocityY;
      const leave =
        success &&
        (distance.value > Math.min(travel * 0.25, 110) || (distance.value > 18 && speed > 750));
      distance.value = withTiming(
        leave ? travel : 0,
        { duration: reduceMotion ? 0 : motion.reveal, easing: Easing.out(Easing.cubic) },
        (finished) => {
          if (finished && leave && dismiss) scheduleOnRN(dismiss);
        },
      );
    });
  const slide = useAnimatedStyle(() => {
    const offset = distance.value + (1 - entrance.value) * extent.value;
    return { transform: side ? [{ translateX: -offset }] : [{ translateY: offset }] };
  });
  const shade = useAnimatedStyle(() => ({
    opacity: entrance.value * Math.max(0, 1 - distance.value / travel),
  }));
  const header = (
    <GestureDetector gesture={drag}>
      <View collapsable={false}>
        {!side && (
          <View
            style={{
              width: size.buttonFace,
              height: space.tiny,
              alignSelf: 'center',
              borderRadius: radius.round,
              backgroundColor: colors.divider,
            }}
          />
        )}
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            paddingLeft: side ? space.small : size.action,
            marginBottom: space.small,
          }}
        >
          <Text
            accessibilityRole="header"
            accessibilityLabel={title}
            numberOfLines={2}
            ellipsizeMode="tail"
            variant={side ? 'heading' : 'title'}
            style={{ flex: 1, textAlign: side ? 'left' : 'center' }}
          >
            {title}
          </Text>
          <Action iconOnly icon={X} label={t('close')} disabled={!canDismiss} onPress={dismiss} />
        </View>
      </View>
    </GestureDetector>
  );
  return (
    <Overlay dismiss={dismiss}>
      <Animated.View style={[StyleSheet.absoluteFill, { backgroundColor: colors.scrim }, shade]} />
      <KeyboardAvoidingView
        style={{ flex: 1, justifyContent: 'flex-end' }}
        behavior={Platform.OS === 'ios' || keyboard ? 'padding' : undefined}
      >
        <Pressable
          accessibilityRole="button"
          accessibilityLabel={t('close')}
          onPress={dismiss}
          disabled={!canDismiss}
          style={StyleSheet.absoluteFill}
        />
        <Animated.View
          onLayout={({ nativeEvent: { layout } }) => {
            extent.value = side ? layout.width : layout.height;
          }}
          accessibilityViewIsModal
          style={[
            {
              backgroundColor: side ? colors.panel : colors.surface,
              paddingBottom: keyboard ? space.tiny : insets.bottom + space.regular,
              paddingTop: space.small,
              paddingHorizontal: space.regular + Math.max(insets.left, insets.right),
              borderTopRightRadius: radius.sheet,
            },
            side
              ? {
                  height: '100%',
                  width: '86%',
                  maxWidth: 400,
                  paddingTop: insets.top + space.small,
                  borderBottomRightRadius: radius.sheet,
                }
              : {
                  alignSelf: 'center',
                  width: '100%',
                  maxWidth: size.column,
                  maxHeight: constrained ? '100%' : '90%',
                  borderTopLeftRadius: radius.sheet,
                },
            slide,
          ]}
        >
          {!constrained && header}
          <ScrollView
            style={{ flexShrink: 1 }}
            keyboardShouldPersistTaps="handled"
            keyboardDismissMode="on-drag"
            contentContainerStyle={{ gap: side ? space.regular : space.small }}
          >
            {constrained && header}
            {children}
          </ScrollView>
        </Animated.View>
      </KeyboardAvoidingView>
    </Overlay>
  );
}
