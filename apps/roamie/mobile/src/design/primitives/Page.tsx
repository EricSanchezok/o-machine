// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronLeft from 'lucide-react-native/icons/chevron-left';
import { type ReactNode, useContext, useEffectEvent, useLayoutEffect } from 'react';
import { BackHandler, KeyboardAvoidingView, Platform, ScrollView, View } from 'react-native';
import Animated, { FadeIn } from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useLanguage } from '../../i18n/Language';
import { useTheme } from '../Theme';
import { motion, radius, size, space } from '../tokens';
import { Action } from './Action';
import { useKeyboardLayout } from './keyboard';
import { PageCovered } from './Overlay';
import { Text } from './Text';

// A covered page never registers a competing Android Back listener, even if
// navigation mounted it after a dialog or a non-dismissible sheet.
export function usePageBack(back?: () => void) {
  const onBack = useEffectEvent(() => back?.());
  const covered = useContext(PageCovered);
  const enabled = !!back && !covered;
  useLayoutEffect(() => {
    if (!enabled) return;
    const listener = BackHandler.addEventListener('hardwareBackPress', () => {
      onBack();
      return true;
    });
    return () => listener.remove();
  }, [enabled]);
}

export function EmptyState({ title, detail }: { title: string; detail?: string }) {
  return (
    <View
      style={{
        alignItems: 'center',
        gap: space.small,
        paddingVertical: space.hero,
        paddingHorizontal: space.regular,
      }}
    >
      <Text variant="row" tone={detail ? 'ink' : 'secondary'} style={{ textAlign: 'center' }}>
        {title}
      </Text>
      {!!detail && (
        <Text variant="detail" tone="secondary" style={{ textAlign: 'center' }}>
          {detail}
        </Text>
      )}
    </View>
  );
}

export function Page({
  title,
  back,
  leading,
  action,
  children,
  scroll = true,
  fadeIn = true,
  footer,
}: {
  title?: string;
  back?: () => void;
  leading?: ReactNode;
  action?: ReactNode;
  children: ReactNode;
  scroll?: boolean;
  fadeIn?: boolean;
  footer?: ReactNode;
}) {
  const { colors, reduceMotion } = useTheme();
  const { t } = useLanguage();
  const insets = useSafeAreaInsets();
  const { visible: keyboard, constrained } = useKeyboardLayout();
  const edge = Math.max(insets.left, insets.right);
  return (
    <KeyboardAvoidingView
      style={{
        flex: 1,
        backgroundColor: scroll ? colors.panel : colors.canvas,
        paddingTop: insets.top,
        paddingHorizontal: edge,
      }}
      behavior={Platform.OS === 'ios' || keyboard ? 'padding' : undefined}
    >
      <Animated.View
        entering={fadeIn && !reduceMotion ? FadeIn.duration(motion.fade) : undefined}
        style={{
          flex: 1,
          alignSelf: 'center',
          width: '100%',
          maxWidth: size.column,
          paddingBottom: keyboard ? 0 : insets.bottom,
        }}
      >
        {!!title && constrained && (
          <Text
            accessibilityRole="header"
            variant="caption"
            numberOfLines={1}
            style={{ textAlign: 'center' }}
          >
            {title}
          </Text>
        )}
        {!!title && !constrained && (
          <View
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              paddingHorizontal: space.medium,
              minHeight: size.bar,
              gap: space.small,
            }}
          >
            {back ? (
              <Action
                iconOnly
                tone="floating"
                icon={ChevronLeft}
                label={t('back')}
                onPress={back}
              />
            ) : (
              (leading ?? <View style={{ width: size.action }} />)
            )}
            <Text
              accessibilityRole="header"
              variant="title"
              numberOfLines={2}
              style={{ flex: 1, textAlign: 'center' }}
            >
              {title}
            </Text>
            {action ?? <View style={{ width: size.action }} />}
          </View>
        )}
        {scroll ? (
          <ScrollView
            keyboardShouldPersistTaps="handled"
            keyboardDismissMode="on-drag"
            contentContainerStyle={{
              padding: space.regular,
              paddingBottom: space.wide,
              gap: space.medium,
              flexGrow: 1,
            }}
          >
            {children}
            {constrained && footer}
          </ScrollView>
        ) : (
          children
        )}
        {footer && (!constrained || !scroll) && (
          <View style={{ paddingHorizontal: space.regular, paddingVertical: space.medium }}>
            {footer}
          </View>
        )}
      </Animated.View>
    </KeyboardAvoidingView>
  );
}

export function Group({ title, children }: { title?: string; children: ReactNode }) {
  const { colors } = useTheme();
  return (
    <View style={{ gap: space.small }}>
      {!!title && (
        <Text variant="caption" tone="secondary" style={{ marginLeft: space.small }}>
          {title}
        </Text>
      )}
      <View style={{ backgroundColor: colors.surface, borderRadius: radius.bubble }}>
        {children}
      </View>
    </View>
  );
}
