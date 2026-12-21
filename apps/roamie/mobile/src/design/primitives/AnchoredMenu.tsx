// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { ReactNode } from 'react';
import { Pressable, ScrollView, StyleSheet, useWindowDimensions, View } from 'react-native';
import Animated, { FadeIn, FadeInDown } from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useLanguage } from '../../i18n/Language';
import { useTheme } from '../Theme';
import { floatingSurface, motion, radius, size, space } from '../tokens';

import { Overlay } from './Overlay';

type Anchor = { top: number; side: 'left' | 'right'; preview: ReactNode } | { bottom: number };

// Shrink the space above the message first. Keeping the preview and the
// actions in one layout prevents window re-measurement during the entrance.
export function AnchoredMenu({
  dismiss,
  anchor,
  children,
}: {
  dismiss: () => void;
  anchor: Anchor;
  children: ReactNode;
}) {
  const { height } = useWindowDimensions();
  const insets = useSafeAreaInsets();
  const { colors, reduceMotion } = useTheme();
  const { t } = useLanguage();
  const surface = floatingSurface(colors);
  const lifted = 'top' in anchor;
  const minTop = insets.top + space.small;
  const bottom = lifted ? insets.bottom + space.medium : anchor.bottom;
  const available = Math.max(size.action, height - minTop - bottom);
  return (
    <Overlay dismiss={dismiss}>
      {lifted && (
        <Animated.View
          entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}
          style={[StyleSheet.absoluteFill, { backgroundColor: colors.veil }]}
        />
      )}
      <Pressable
        style={StyleSheet.absoluteFill}
        accessibilityRole="button"
        accessibilityLabel={t('close')}
        onPress={dismiss}
      />
      <View
        pointerEvents="box-none"
        style={{
          flex: 1,
          width: '100%',
          maxWidth: size.column,
          alignSelf: 'center',
          paddingTop: minTop,
          paddingBottom: bottom,
          paddingHorizontal: Math.max(insets.left, insets.right) + space.regular,
          justifyContent: lifted ? 'flex-start' : 'flex-end',
        }}
      >
        {lifted && (
          <View
            pointerEvents="none"
            style={{ height: Math.max(0, anchor.top - minTop), flexShrink: 1 }}
          />
        )}
        <Animated.View
          pointerEvents="box-none"
          accessibilityViewIsModal
          onAccessibilityEscape={dismiss}
          entering={reduceMotion ? undefined : FadeInDown.duration(motion.reveal)}
          style={{
            maxHeight: available,
            alignItems: lifted && anchor.side === 'right' ? 'flex-end' : 'flex-start',
            gap: space.small,
          }}
        >
          {lifted && (
            <View
              pointerEvents="none"
              accessible={false}
              accessibilityElementsHidden
              importantForAccessibility="no-hide-descendants"
              style={{
                maxHeight: available * 0.4,
                maxWidth: '88%',
                overflow: 'hidden',
                borderRadius: radius.message,
                boxShadow: surface.boxShadow,
              }}
            >
              {anchor.preview}
            </View>
          )}
          <View
            style={[
              surface,
              { width: size.menu, maxWidth: '100%', borderRadius: radius.sheet, flexShrink: 1 },
            ]}
          >
            <ScrollView
              keyboardShouldPersistTaps="always"
              bounces={false}
              style={{ flexGrow: 0 }}
              contentContainerStyle={{ paddingVertical: space.snug, paddingHorizontal: space.tiny }}
            >
              {children}
            </ScrollView>
          </View>
        </Animated.View>
      </View>
    </Overlay>
  );
}
